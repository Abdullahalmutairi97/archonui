//! The attach popover and the ways files reach a message: the popover's rows, the file picker, drops
//! and pasted images. Spec: chat.md §3, §4.3.

use super::{
    picker::{popover_shadow, Pop},
    Shell,
};
use crate::{
    app::workspace::RightTab,
    engine::attach::{Attachment, MAX_FILES},
    store, workspace,
};
use gpui::{
    div, prelude::*, AnyElement, ClickEvent, ClipboardEntry, Context, ImageFormat, PathPromptOptions,
    SharedString,
};
use crate::ui::scale::px;
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// How many recently changed files the popover offers.
const RECENT_FILES: usize = 4;
/// Folders below the session's folder that the recent-file scan reads.
const SCAN_DEPTH: usize = 4;
/// Entries the recent-file scan reads at most, so a huge folder cannot stall opening the popover.
const SCAN_ENTRIES: usize = 5000;

impl Shell {
    /// The attach button: opens the attach popover, or closes it if it is open.
    pub(super) fn toggle_attach(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.composers.pop(id) == Some(Pop::Attach) {
            self.close_popover(id, cx);
            return;
        }
        let Some(s) = self.state.session(id) else { return };
        // A chat on another device has its folder there; this device's files at that path aren't its.
        let recent = if s.origin.is_some() { Vec::new() } else { recent_files(&s.cwd) };
        self.composers.set_recent(id, recent);
        self.open_popover(id, Pop::Attach, cx);
    }

    /// Adds `paths` to the files session `id`'s next message carries. Files past the limit, files
    /// already attached and files that cannot be read are skipped, with a toast for each problem.
    pub(in crate::ui) fn add_files(&mut self, id: &str, paths: &[PathBuf], cx: &mut Context<Self>) {
        let pending = self.state.pending(id);
        let room = MAX_FILES.saturating_sub(pending.len());
        let mut taken: Vec<PathBuf> = pending.iter().map(|a| a.path.clone()).collect();
        let (mut files, mut problems, mut full) = (Vec::new(), Vec::new(), false);
        for path in paths {
            if taken.contains(path) {
                continue;
            }
            if files.len() == room {
                full = true;
                break;
            }
            match Attachment::inspect(path) {
                Ok(file) => {
                    taken.push(path.clone());
                    files.push(file);
                }
                Err(problem) => problems.push(problem),
            }
        }
        if !files.is_empty() {
            self.state.add_pending(id, files);
        }
        if full {
            self.toast(format!("A message takes at most {MAX_FILES} files."), cx);
        }
        if !problems.is_empty() {
            self.toast(problems.join(" "), cx);
        }
        cx.notify();
    }

    /// Ctrl+V with files or an image on the clipboard: attaches the files, or saves the image into the
    /// session's attachments and attaches that. Returns false for anything else, so the text paste goes ahead.
    pub(super) fn paste_attachment(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let copied = copied_files();
        if !copied.is_empty() {
            self.add_files(id, &copied, cx);
            return true;
        }
        let Some(item) = cx.read_from_clipboard() else { return false };
        // A copied file that only reached us as text. Paths that don't exist are just text about files.
        let named = item.text().map_or_else(Vec::new, |text| file_uris(&text));
        if !named.is_empty() && named.iter().all(|path| path.exists()) {
            self.add_files(id, &named, cx);
            return true;
        }
        let Some(image) = item.entries().iter().find_map(|e| match e {
            ClipboardEntry::Image(image) => Some(image),
            ClipboardEntry::String(_) => None,
        }) else {
            return false;
        };
        if image.bytes().is_empty() {
            return false;
        }
        let ext = match image.format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
            ImageFormat::Gif => "gif",
            _ => {
                self.toast("That image format can't be attached", cx);
                return true;
            }
        };
        let name = format!("pasted-{}.{ext}", store::now());
        match store::store_bytes(id, &name, image.bytes()) {
            Ok(path) => self.add_files(id, &[path], cx),
            Err(problem) => self.toast(format!("Couldn't save the pasted image: {problem}"), cx),
        }
        true
    }

    /// The attach popover: recent files, then the browser and terminal captures, then the file picker.
    pub(super) fn render_attach_popover(&self, id: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.theme;
        let mut rows: Vec<AnyElement> = Vec::new();
        let cwd = self.state.session(id).map(|s| s.cwd.clone()).unwrap_or_default();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(device) = self.chat_device(id) {
            rows.push(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(11.5))
                    .text_color(theme.muted.to_hsla())
                    .child(format!("Recent files are on {device}; files attached here are sent there."))
                    .into_any_element(),
            );
        }
        for (i, path) in self.composers.recent(id).iter().enumerate() {
            let (id, path) = (id.to_string(), path.clone());
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            let folder = path.parent().map(|p| short_folder(p, &cwd, home.as_deref())).unwrap_or_default();
            rows.push(self.attach_row(
                format!("composer-recent-{id}-{i}"),
                name,
                folder,
                cx,
                move |this, cx| {
                    this.add_files(&id, std::slice::from_ref(&path), cx);
                    this.close_popover(&id, cx);
                },
            ));
        }
        let (browser_id, terminal_id, upload_id) = (id.to_string(), id.to_string(), id.to_string());
        rows.push(self.attach_row(
            format!("composer-browser-{id}"),
            "Browser screenshot".into(),
            "Attach what the browser shows".into(),
            cx,
            move |this, cx| {
                this.capture_browser_screenshot(&browser_id, cx);
                this.close_popover(&browser_id, cx);
            },
        ));
        rows.push(self.attach_row(
            format!("composer-terminal-{id}"),
            "Terminal output".into(),
            "Attach the terminal's recent output".into(),
            cx,
            move |this, cx| {
                this.capture_terminal_output(&terminal_id, cx);
                this.close_popover(&terminal_id, cx);
            },
        ));
        rows.push(self.attach_row(
            format!("composer-upload-{id}"),
            "Upload from disk…".into(),
            "Choose files to attach".into(),
            cx,
            move |this, cx| {
                this.close_popover(&upload_id, cx);
                this.pick_files(&upload_id, cx);
            },
        ));

        div()
            .w(px(300.))
            .p(px(6.))
            .rounded(px(10.))
            .bg(theme.pop.to_hsla())
            .border_1()
            .border_color(theme.line2.to_hsla())
            .shadow(popover_shadow())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(10.5))
                    .text_color(theme.muted.to_hsla())
                    .child("ATTACH"),
            )
            .children(rows)
    }

    /// One row of the attach popover: a label over a detail line. `choose` runs when it is clicked.
    fn attach_row(
        &self,
        row_id: String,
        label: String,
        detail: String,
        cx: &mut Context<Self>,
        choose: impl Fn(&mut Shell, &mut Context<Shell>) + 'static,
    ) -> AnyElement {
        let theme = &self.theme;
        div()
            .id(SharedString::from(row_id))
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|h| h.bg(theme.line2.to_hsla()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| choose(this, cx)))
            .child(div().text_size(px(13.)).text_color(theme.fg.to_hsla()).truncate().child(label))
            .child(div().text_size(px(11.)).text_color(theme.muted.to_hsla()).truncate().child(detail))
            .into_any_element()
    }

    /// Asks for files, then attaches the ones picked to session `id`. A cancelled picker does nothing.
    fn pick_files(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_string();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            this.update(cx, |this, cx| this.add_files(&id, &paths, cx)).ok();
        })
        .detach();
    }

    /// Attaches what the Browser tab shows to session `id`'s next message.
    fn capture_browser_screenshot(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.browser_screenshot(cx) {
            Some(path) => self.add_files(id, &[path], cx),
            None => {
                self.show_tool_tab(RightTab::Browser, cx);
                self.toast("Open a page in the Browser tab first", cx);
            }
        }
    }

    /// Attaches the visible text of the focused session's terminal to session `id`'s next message.
    fn capture_terminal_output(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(text) = self.terminal_capture().filter(|t| !t.trim().is_empty()) else {
            self.show_tool_tab(RightTab::Terminal, cx);
            self.toast("The terminal has no output yet", cx);
            return;
        };
        match crate::store::store_bytes(id, "terminal.log", text.as_bytes()) {
            Ok(path) => self.add_files(id, &[path], cx),
            Err(e) => self.toast(format!("Could not save the terminal output: {e}"), cx),
        }
    }
}

/// The most recently changed files in `root` and the folders below it, newest first. Hidden entries
/// and `target` and `node_modules` folders are skipped.
fn recent_files(root: &Path) -> Vec<PathBuf> {
    // Only a project folder is scanned, and listing goes through the workspace helpers (which skip
    // ignored and build folders); symlinks are not followed, so a link out of the project is never offered.
    let Ok(root) = workspace::project_root(root) else { return Vec::new() };
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut dirs = vec![(root.clone(), 0usize)];
    let mut seen = 0;
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(entries) = workspace::list_dir(&root, &dir) else { continue };
        for entry in entries {
            seen += 1;
            if seen > SCAN_ENTRIES {
                dirs.clear();
                break;
            }
            if entry.name.starts_with('.') {
                continue;
            }
            if entry.is_dir {
                if depth + 1 < SCAN_DEPTH {
                    dirs.push((entry.path, depth + 1));
                }
            } else if let Ok(meta) = fs::symlink_metadata(&entry.path) {
                if meta.file_type().is_file() {
                    if let Ok(modified) = meta.modified() {
                        found.push((modified, entry.path));
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(RECENT_FILES).map(|(_, path)| path).collect()
}

/// A recent file's folder as the attach popover shows it: relative to the session's folder (`.` for the
/// folder itself), else with the home folder as `~`. Full paths ran past the popover's edge.
fn short_folder(folder: &Path, cwd: &Path, home: Option<&Path>) -> String {
    if let Ok(rest) = folder.strip_prefix(cwd) {
        return if rest.as_os_str().is_empty() { ".".into() } else { rest.display().to_string() };
    }
    match home.and_then(|h| folder.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.display().to_string(),
    }
}

/// The file paths in a file manager's clipboard text: `file:` addresses, one per line, under the
/// "copy" or "cut" line GNOME's format starts with. Empty unless every line is a local file.
fn file_uris(text: &str) -> Vec<PathBuf> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).peekable();
    if lines.peek().is_some_and(|l| matches!(*l, "copy" | "cut")) {
        lines.next();
    }
    lines.map(file_uri).collect::<Option<Vec<_>>>().unwrap_or_default()
}

/// The local path of a `file:` address; `None` for other addresses and for files on another host.
fn file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file:")?;
    let path = match rest.strip_prefix("//") {
        Some(authority) => {
            let slash = authority.find('/')?;
            if !matches!(&authority[..slash], "" | "localhost") {
                return None;
            }
            &authority[slash..]
        }
        None => rest,
    };
    let bytes = percent_decode(path);
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    };
    // `file:///C:/x` is `C:/x` on Windows.
    #[cfg(not(unix))]
    let path = PathBuf::from(String::from_utf8_lossy(&bytes).trim_start_matches('/'));
    Some(path)
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

/// The files a file manager put on the clipboard. GPUI only reads a clipboard's text and images, so the
/// list comes from the desktop's clipboard tool. Empty without one, or when no files were copied.
#[cfg(target_os = "linux")]
fn copied_files() -> Vec<PathBuf> {
    const FILE_TYPES: [&str; 2] = ["text/uri-list", "x-special/gnome-copied-files"];
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let (tool, list, read): (&str, &[&str], &[&str]) = if wayland {
        ("wl-paste", &["--list-types"], &["--no-newline", "--type"])
    } else {
        ("xclip", &["-selection", "clipboard", "-o", "-target", "TARGETS"], &["-selection", "clipboard", "-o", "-target"])
    };
    let Some(types) = tool_output(tool, list, None) else { return Vec::new() };
    let types = String::from_utf8_lossy(&types);
    let Some(kind) = FILE_TYPES.into_iter().find(|t| types.lines().any(|l| l.trim() == *t)) else { return Vec::new() };
    tool_output(tool, read, Some(kind)).map_or_else(Vec::new, |list| file_uris(&String::from_utf8_lossy(&list)))
}

#[cfg(not(target_os = "linux"))]
fn copied_files() -> Vec<PathBuf> {
    Vec::new()
}

/// What a clipboard tool prints, or `None` if it is missing, fails or takes too long: this runs on the
/// UI thread, and an unresponsive clipboard owner must not freeze the app.
#[cfg(target_os = "linux")]
fn tool_output(tool: &str, args: &[&str], last: Option<&str>) -> Option<Vec<u8>> {
    use std::{io::Read, process::{Command, Stdio}, sync::mpsc, time::Duration};
    let mut child = Command::new(tool)
        .args(args)
        .args(last)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(Duration::from_secs(1));
    if out.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    out.ok().filter(|_| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_file_lists_become_paths() {
        assert_eq!(file_uris("file:///home/a/b.png\r\nfile:///tmp/my%20notes.txt\r\n"), [Path::new("/home/a/b.png"), Path::new("/tmp/my notes.txt")]);
        assert_eq!(file_uris("copy\nfile://localhost/tmp/%D8%A7.png"), [Path::new("/tmp/ا.png")]);
        assert_eq!(file_uris("# a comment\nfile:/tmp/100%.txt"), [Path::new("/tmp/100%.txt")]);
    }

    #[test]
    fn clipboard_text_that_is_not_only_local_files_stays_text() {
        for text in ["", "hello", "/tmp/a.png", "copy", "https://a.b/c.png", "file://server/share/a.png", "file:///tmp/a\nand some words"] {
            assert!(file_uris(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn recent_file_folders_are_shown_short() {
        let (cwd, home) = (Path::new("/home/a/proj"), Some(Path::new("/home/a")));
        assert_eq!(short_folder(Path::new("/home/a/proj/src/ui"), cwd, home), "src/ui");
        assert_eq!(short_folder(Path::new("/home/a/proj"), cwd, home), ".");
        assert_eq!(short_folder(Path::new("/home/a/other/x"), cwd, home), "~/other/x");
        assert_eq!(short_folder(Path::new("/etc"), cwd, home), "/etc");
        assert_eq!(short_folder(Path::new("/home/a/x"), cwd, None), "/home/a/x");
    }

    #[test]
    fn recent_files_skip_hidden_and_build_folders_and_stop_at_the_depth_limit() {
        let root = std::env::temp_dir().join(format!("archonui-recent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["target", "node_modules", "src/a/b/c/d"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("main.rs"), "").unwrap();
        fs::write(root.join(".env"), "").unwrap();
        fs::write(root.join("target/out"), "").unwrap();
        fs::write(root.join("node_modules/dep.js"), "").unwrap();
        fs::write(root.join("src/a/b/c/d/deep.txt"), "").unwrap();

        let names: Vec<String> = recent_files(&root)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let _ = fs::remove_dir_all(&root);

        assert!(names.contains(&"main.rs".to_string()), "{names:?}");
        assert!(!names.iter().any(|n| n == ".env" || n == "out" || n == "dep.js"), "{names:?}");
        assert!(!names.contains(&"deep.txt".to_string()), "{names:?}");
    }
}
