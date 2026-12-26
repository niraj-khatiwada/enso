use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

/// enso's own folder inside a system folder (config or app data). Earlier
/// versions called it "Enso"; that folder is renamed once, so settings,
/// workspaces and the welcome note carry over (on case-sensitive file systems
/// the two names would otherwise be separate folders).
pub fn app_folder(base: PathBuf) -> PathBuf {
    let folder = base.join("enso");
    let earlier = base.join("Enso");
    if !folder.exists() && earlier.is_dir() {
        let _ = fs::rename(&earlier, &folder);
    }
    folder
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|v| v.to_str()).is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "md" | "markdown" | "mdown" | "mkd" | "mdx"
        )
    })
}

pub fn read_text(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    if bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "This appears to be a binary file. enso opens UTF-8 text files.",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "This file is not UTF-8 text."))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Title,
    Created,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeSort {
    pub by: SortBy,
    pub descending: bool,
    pub folders_first: bool,
}

impl Default for TreeSort {
    fn default() -> Self {
        Self { by: SortBy::Title, descending: false, folders_first: true }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub directory: bool,
    /// Only the timestamp requested by the current sort, if available.
    pub date: Option<SystemTime>,
}

impl TreeSort {
    fn sort(self, entries: &mut [Entry]) {
        // Cache each visible title once. It breaks ties for identical dates
        // and provides a fallback on filesystems without creation times.
        let key = |e: &Entry| (
            e.date,
            tree_label(&e.path, e.directory).to_lowercase(),
            e.path.file_name().map(ToOwned::to_owned),
        );
        // Direction applies within each group. Missing timestamps always go last.
        let group = |e: &Entry| (self.folders_first && !e.directory, e.date.is_none());
        if self.descending {
            entries.sort_by_cached_key(|e| (group(e), std::cmp::Reverse(key(e))));
        } else {
            entries.sort_by_cached_key(|e| (group(e), key(e)));
        }
    }
}

/// Only hide the Markdown suffix in the tree. Filesystem operations always
/// use the real path, including its original extension and case.
pub fn tree_label(path: &Path, directory: bool) -> String {
    let name = if !directory && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
        path.file_stem()
    } else {
        path.file_name()
    };
    name.unwrap_or_default().to_string_lossy().into_owned()
}

pub fn list_folder(path: &Path, sort: TreeSort) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        // Do not follow symlinks into another workspace or cycles.
        if kind.is_symlink() || !(kind.is_dir() || kind.is_file()) {
            continue;
        }
        // Hidden entries (.git, .DS_Store, Enso's own .assets) stay out of the tree.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        entries.push(Entry {
            path: entry.path(),
            directory: kind.is_dir(),
            date: match sort.by {
                SortBy::Title => None,
                SortBy::Created => entry.metadata().and_then(|m| m.created()).ok(),
                SortBy::Modified => entry.metadata().and_then(|m| m.modified()).ok(),
            },
        });
    }
    sort.sort(&mut entries);
    Ok(entries)
}

/// A single path component the user typed, never a route out of its folder.
fn plain_name(name: &str) -> io::Result<&Path> {
    if name.trim().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Enter a name."));
    }
    // Use the same rules across workspaces synced to Windows, macOS and Linux.
    let device = name.split('.').next().unwrap_or_default().trim().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || device.strip_prefix("COM").or_else(|| device.strip_prefix("LPT"))
            .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"));
    if reserved || name.ends_with(['.', ' ']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Use a non-reserved name without a trailing space or period."));
    }
    let relative = Path::new(name);
    if relative.components().count() != 1
        || !matches!(relative.components().next(), Some(Component::Normal(_)))
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.contains(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Names cannot contain / \\ : * ? \" < > | or control characters.",
        ));
    }
    Ok(relative)
}

pub fn create_document(root: &Path, name: &str) -> io::Result<PathBuf> {
    let relative = plain_name(name)?;
    if name.eq_ignore_ascii_case(".md") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Enter a document name before .md."));
    }
    let path = if is_markdown(relative) { root.join(relative) } else { root.join(format!("{name}.md")) };
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok(path)
}

pub fn create_folder(root: &Path, name: &str) -> io::Result<PathBuf> {
    let path = root.join(plain_name(name)?);
    fs::create_dir(&path)?;
    Ok(path)
}

/// Where pasted images are kept, relative to the workspace root.
pub const IMAGES_DIR: &str = ".assets/images";

/// Whether `path` names an image the reading view can show.
pub fn is_image(path: &Path) -> bool {
    path.extension().and_then(|v| v.to_str()).is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "ico"
        )
    })
}

/// Store pasted image bytes under `root/.assets/images`, named after `stem`
/// (or a timestamp) and never replacing an image already there.
pub fn save_image(
    root: &Path,
    stem: Option<&str>,
    bytes: &[u8],
    extension: &str,
) -> io::Result<PathBuf> {
    let dir = root.join(IMAGES_DIR);
    fs::create_dir_all(&dir)?;
    let stem = stem.map(str::to_owned).unwrap_or_else(|| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        format!("image-{stamp}")
    });
    for attempt in 0.. {
        let name = if attempt == 0 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}-{attempt}.{extension}")
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

/// Copy an image file (say, one copied in Finder) into `root/.assets/images`,
/// keeping its name.
pub fn import_image(root: &Path, source: &Path) -> io::Result<PathBuf> {
    let bytes = fs::read(source)?;
    let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned());
    let extension = source
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "png".into());
    save_image(root, stem.as_deref(), &bytes, &extension)
}

/// `to` written relative to the folder `from`, with forward slashes, as a
/// Markdown link expects.
pub fn relative_link(from: &Path, to: &Path) -> String {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".into(); from.len() - shared];
    parts.extend(
        to[shared..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

/// Move a file or folder to the system Trash (Recycle Bin on Windows), where it
/// can still be restored. Never deleted outright without asking: an `Err` of
/// kind `Interrupted` means the user chose to keep it.
pub fn move_to_trash(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // NSFileManager rather than the crate's default of scripting Finder,
        // which needs permission to control Finder and fails without it.
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut trash = trash::TrashContext::default();
        trash.set_delete_method(DeleteMethod::NsFileManager);
        trash.delete(path).map_err(io::Error::other)
    }
    #[cfg(windows)]
    {
        recycle(path)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        trash::delete(path).map_err(io::Error::other)
    }
}

/// The Windows shell's delete, sent to the Recycle Bin. Where an item can't be
/// recycled (a network or shared drive, or too big for the bin) Windows asks
/// before deleting it permanently: the trash crate answered that for the user,
/// so files on such drives vanished for good.
#[cfg(windows)]
fn recycle(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
        SHFILEOPSTRUCTW, SHFileOperationW,
    };
    let path = std::path::absolute(path)?;
    // A list of paths, each NUL-terminated, ending in an extra NUL.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `from` is double-NUL-terminated and outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    if operation.fAnyOperationsAborted != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Nothing was deleted.",
        ));
    }
    if code != 0 {
        return Err(io::Error::other(format!(
            "Windows could not delete it (error {code:#x})."
        )));
    }
    Ok(())
}

/// Rename a file or folder in place. Never replaces another entry, though a
/// change of case alone is allowed on case-insensitive volumes.
pub fn rename(path: &Path, name: &str) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "This item cannot be renamed."))?;
    let relative = plain_name(name)?;
    let target = if let Some(ext) = path.extension().filter(|ext| ext.eq_ignore_ascii_case("md"))
        && !path.is_dir()
    {
        if name == tree_label(path, false) {
            return Ok(path.to_path_buf());
        }
        if relative.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
            parent.join(relative)
        } else {
            parent.join(format!("{name}.{}", ext.to_string_lossy()))
        }
    } else {
        parent.join(relative)
    };
    if target == path {
        return Ok(target);
    }
    if fs::symlink_metadata(&target).is_ok()
        && fs::canonicalize(&target)? != fs::canonicalize(path)?
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Another file already has that name.",
        ));
    }
    fs::rename(path, &target)?;
    Ok(target)
}

/// Move a file or folder into the folder `dir`, keeping its name. Never
/// replaces another entry, and a folder can't go inside itself.
pub fn move_into(path: &Path, dir: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "This item can't be moved."))?;
    let target = dir.join(name);
    if target == path {
        return Ok(target);
    }
    if dir.starts_with(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A folder can't be moved into itself.",
        ));
    }
    // A name already taken there: both are kept, the moved one numbered.
    let target = free_name(path, dir);
    fs::rename(path, &target)?;
    Ok(target)
}

/// `source`'s name in `dir`, or the first free numbered one: "note 2.md",
/// "folder 2".
fn free_name(source: &Path, dir: &Path) -> PathBuf {
    let name = Path::new(source.file_name().unwrap_or_default());
    let stem = name.file_stem().unwrap_or_default().to_string_lossy();
    let extension = name.extension().map(|e| format!(".{}", e.to_string_lossy()));
    let mut target = dir.join(name);
    let mut n = 2;
    while fs::symlink_metadata(&target).is_ok() {
        target = if source.is_dir() {
            dir.join(format!("{} {n}", name.to_string_lossy()))
        } else {
            dir.join(format!("{stem} {n}{}", extension.as_deref().unwrap_or("")))
        };
        n += 1;
    }
    target
}

/// Copy a file or folder (from Finder, say) into `dir`. A name already taken
/// gets a number, as Finder does: "Note 2.md".
pub fn copy_into(source: &Path, dir: &Path) -> io::Result<PathBuf> {
    source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "This item can't be copied."))?;
    let target = free_name(source, dir);
    // Into itself (or a folder inside it): copied whole beside it first, under
    // a hidden name, then moved in, so the copy never copies itself again.
    if source.is_dir() && dir.starts_with(source) {
        let parent = source.parent().unwrap_or(dir);
        let staging = (0..)
            .map(|n| parent.join(format!(".enso-copy-{}-{n}", std::process::id())))
            .find(|p| fs::symlink_metadata(p).is_err())
            .expect("a free name");
        if let Err(error) = copy_recursive(source, &staging) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        fs::rename(&staging, &target)?;
        return Ok(target);
    }
    copy_recursive(source, &target)?;
    Ok(target)
}

fn copy_recursive(source: &Path, target: &Path) -> io::Result<()> {
    if source.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &target.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(source, target).map(|_| ())
    }
}

/// Detect changes by another application before writing. Keep the original file
/// intact until a complete replacement has been written beside it.
/// What `changed_on_disk` found for one open file.
pub struct DiskChange {
    pub id: gpui_kit::EntityId,
    /// The file's new stamp, and its text if that differs from enso's copy;
    /// `None` if the file is gone or unreadable.
    pub now: Option<((std::time::SystemTime, u64), Option<String>)>,
}

/// Compare open files with the disk. Each entry is a document's id, path,
/// the stamp it was last checked at and the text enso last saved or loaded.
/// Files whose modified time and size haven't moved are not read.
pub fn changed_on_disk(
    open: Vec<(gpui_kit::EntityId, PathBuf, Option<(std::time::SystemTime, u64)>, std::sync::Arc<String>)>,
) -> Vec<DiskChange> {
    open.into_iter()
        .filter_map(|(id, path, stamp, saved)| {
            let Ok(meta) = fs::metadata(&path) else {
                return Some(DiskChange { id, now: None });
            };
            let now = (meta.modified().ok()?, meta.len());
            if stamp == Some(now) {
                return None;
            }
            let Ok(text) = read_text(&path) else {
                return Some(DiskChange { id, now: None });
            };
            let text = (text != *saved).then_some(text);
            Some(DiskChange { id, now: Some((now, text)) })
        })
        .collect()
}

pub struct FolderWatch {
    pub path: PathBuf,
    pub stamp: Option<SystemTime>,
    pub watch_modified: Option<Arc<[Entry]>>,
}

/// Editing a file in place need not touch the parent directory. Only check
/// individual modification times when they determine the displayed order.
pub fn changed_folders(shown: Vec<FolderWatch>) -> Vec<(PathBuf, bool)> {
    shown
        .into_iter()
        .filter_map(|folder| match fs::metadata(&folder.path).and_then(|m| m.modified()) {
            Ok(now) => {
                let changed = Some(now) != folder.stamp || folder.watch_modified.is_some_and(|entries| {
                    entries.iter().any(|e| fs::symlink_metadata(&e.path).and_then(|m| m.modified()).ok() != e.date)
                });
                changed.then_some((folder.path, true))
            }
            Err(_) => Some((folder.path, false)),
        })
        .collect()
}

pub fn save(path: &Path, expected: &str, content: &str) -> io::Result<()> {
    log::info!(target: "enso::files", "file.save.begin path={path:?} bytes={}", content.len());
    let result = (|| {
        if read_text(path)? != expected {
            return Err(io::Error::other(
                "The file changed on disk. Automatic saving stopped to preserve both versions; your edits remain open in enso.",
            ));
        }
        replace(path, content)
    })();
    match &result {
        Ok(()) => log::info!(target: "enso::files", "file.save.complete path={path:?} bytes={}", content.len()),
        Err(error) => log::error!(target: "enso::files", "file.save.failed path={path:?} error={error:?}"),
    }
    result
}

pub fn save_as(path: &Path, content: &str) -> io::Result<()> {
    log::info!(target: "enso::files", "file.create.begin path={path:?} bytes={}", content.len());
    // A new path must never overwrite another document accidentally.
    let result = (|| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()
    })();
    match &result {
        Ok(()) => log::info!(target: "enso::files", "file.create.complete path={path:?}"),
        Err(error) => log::error!(target: "enso::files", "file.create.failed path={path:?} error={error:?}"),
    }
    result
}

fn replace(path: &Path, content: &str) -> io::Result<()> {
    let temp = path.with_file_name(format!(
        ".enso-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(&temp, fs::metadata(path)?.permissions())?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn moving_and_copying_entries_never_replace_anything() {
        let root = std::env::temp_dir().join(format!("enso-move-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/inner")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("note.md"), "x").unwrap();
        fs::write(root.join("b/note.md"), "taken").unwrap();
        // Same name already there: both kept, the moved one numbered.
        let moved = move_into(&root.join("note.md"), &root.join("b")).unwrap();
        assert_eq!(moved, root.join("b/note 2.md"));
        assert_eq!(fs::read_to_string(root.join("b/note.md")).unwrap(), "taken");
        assert_eq!(fs::read_to_string(&moved).unwrap(), "x");
        // A folder can't go inside itself.
        assert!(move_into(&root.join("a"), &root.join("a/inner")).is_err());
        let moved = move_into(&moved, &root.join("a")).unwrap();
        assert_eq!(moved, root.join("a/note 2.md"));
        // Copies take a number when the name is taken, folders included.
        assert_eq!(copy_into(&root.join("b/note.md"), &root.join("b")).unwrap(), root.join("b/note 2.md"));
        assert_eq!(copy_into(&root.join("a"), &root.join("b")).unwrap(), root.join("b/a"));
        assert!(root.join("b/a/inner").is_dir() && root.join("b/a/note 2.md").is_file());
        assert_eq!(copy_into(&root.join("a"), &root.join("b")).unwrap(), root.join("b/a 2"));
        // A folder copied into itself, or deeper inside itself: copied once.
        assert_eq!(copy_into(&root.join("a"), &root.join("a")).unwrap(), root.join("a/a"));
        assert!(root.join("a/a/inner").is_dir() && !root.join("a/a/a").exists());
        assert_eq!(copy_into(&root.join("a"), &root.join("a/inner")).unwrap(), root.join("a/inner/a"));
        assert!(root.join("a/inner/a/a/note 2.md").is_file() && !root.join("a/inner/a/inner/a").exists());
        assert!(fs::read_dir(&root).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".enso-copy")));
        fs::remove_dir_all(root).unwrap();
    }

    use super::*;

    /// Moves a scratch file to the real Trash / Recycle Bin, so it is not run
    /// by default: `cargo test --bin enso trash_keeps_files -- --ignored`.
    #[test]
    #[ignore]
    fn trash_keeps_files() {
        let dir = std::env::temp_dir().join(format!("enso-trash-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("enso-trash-check.md");
        fs::write(&file, "check").unwrap();
        move_to_trash(&file).unwrap();
        assert!(!file.exists());
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn links_are_relative_to_the_document() {
        let root = Path::new("/w");
        let image = Path::new("/w/.assets/images/a.png");
        assert_eq!(relative_link(root, image), ".assets/images/a.png");
        assert_eq!(
            relative_link(Path::new("/w/notes/daily"), image),
            "../../.assets/images/a.png"
        );
    }
    #[test]
    fn tree_sort_handles_missing_and_equal_creation_dates() {
        use std::time::{Duration, UNIX_EPOCH};
        let entry = |name: &str, seconds: Option<u64>| Entry {
            path: name.into(),
            directory: false,
            date: seconds.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
        };
        let mut entries = [
            entry("z.md", None), entry("Bravo.md", Some(10)), entry("alpha.md", Some(10)),
            entry("Charlie.md", Some(5)), entry("A.md", None),
        ];
        let sort = TreeSort { by: SortBy::Created, ..Default::default() };
        let names = |entries: &[Entry]| entries.iter().map(|e| tree_label(&e.path, false)).collect::<Vec<_>>();
        sort.sort(&mut entries);
        assert_eq!(names(&entries), ["Charlie", "alpha", "Bravo", "A", "z"]);
        TreeSort { descending: true, ..sort }.sort(&mut entries);
        assert_eq!(names(&entries), ["Bravo", "alpha", "Charlie", "z", "A"]);
    }

    #[test]
    fn sidebar_names_are_portable_and_keep_markdown_extensions_on_disk() {
        for name in ["", "   ", ".", "..", "a/b", "a\\b", "a:b", "a*", "a?", "a|b", "a\"b", "<a>", "a\u{0}", "a\nb",
            "name.", "name ", "CON", "aux.txt", "nul", "PrN", "lpt9.md", "COM1", "COM¹.txt"] {
            assert!(plain_name(name).is_err(), "{name:?}");
        }
        for name in ["Console", "COM10", "Meeting notes", "v2.0", "メモ"] {
            assert!(plain_name(name).is_ok(), "{name:?}");
        }
        let root = std::env::temp_dir().join(format!("enso-sidebar-names-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = create_document(&root, "Notes.v2").unwrap();
        assert_eq!(path, root.join("Notes.v2.md"));
        assert_eq!(tree_label(&path, false), "Notes.v2");
        assert!(create_document(&root, "Notes.v2.md").is_err());
        assert!(create_document(&root, ".md").is_err());
        let path = create_document(&root, "Page.MD").unwrap();
        assert_eq!(tree_label(&path, false), "Page");
        assert_eq!(rename(&path, "New.v1").unwrap(), root.join("New.v1.MD"));
        assert_eq!(tree_label(&root.join("Folder.md"), true), "Folder.md");
        assert_eq!(tree_label(&root.join("logo.png"), false), "logo.png");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_lifecycle_guards_existing_data() {
        let root = std::env::temp_dir().join(format!("enso-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert!(create_document(&root, "../escape.md").is_err());
        assert!(create_document(&root, "a\\b.md").is_err());
        let path = create_document(&root, "note.md").unwrap();
        assert!(create_document(&root, "note.md").is_err());
        let folder = create_folder(&root, "drafts").unwrap();
        assert!(folder.is_dir());
        assert!(create_folder(&root, "drafts").is_err());
        assert!(create_folder(&root, "../out").is_err());
        create_document(&root, "other.md").unwrap();
        assert!(rename(&path, "other.md").is_err());
        assert!(rename(&path, "../escape.md").is_err());
        let path = rename(&path, "renamed.md").unwrap();
        let path = rename(&path, "note.md").unwrap();
        save(&path, "", "# Hello\nनमस्ते").unwrap();
        assert_eq!(read_text(&path).unwrap(), "# Hello\nनमस्ते");
        fs::write(&path, "external edit").unwrap();
        assert!(save(&path, "# Hello\nनमस्ते", "my edit").is_err());
        assert!(save_as(&path, "overwrite").is_err());
        assert_eq!(read_text(&path).unwrap(), "external edit");
        let image = save_image(&root, None, b"png bytes", "png").unwrap();
        assert!(image.starts_with(root.join(".assets/images")));
        assert_ne!(save_image(&root, None, b"again", "png").unwrap(), image);
        let source = root.join("Photo.JPG");
        fs::write(&source, b"jpeg bytes").unwrap();
        let imported = import_image(&root, &source).unwrap();
        assert_eq!(imported, root.join(".assets/images/Photo.jpg"));
        assert_eq!(fs::read(&imported).unwrap(), b"jpeg bytes");
        assert_eq!(
            import_image(&root, &source).unwrap(),
            root.join(".assets/images/Photo-1.jpg")
        );
        assert!(is_image(&source) && !is_image(&root.join("notes.md")));
        assert!(
            list_folder(&root, TreeSort::default())
                .unwrap()
                .iter()
                .all(|e| !e.path.file_name().unwrap().to_string_lossy().starts_with('.'))
        );
        fs::write(root.join("binary"), [0, 1, 2]).unwrap();
        assert!(read_text(&root.join("binary")).is_err());
        assert!(is_markdown(Path::new("NOTE.MD")));
        fs::remove_dir_all(root).unwrap();
    }
}
