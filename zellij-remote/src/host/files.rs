//! Files shown in a pane, for a device to open: `file.find` looks for paths in what the pane
//! shows (its viewport, as `zellij subscribe` prints it), resolves them against the pane's
//! folder, and offers the images, videos and text files among them; `file.read` reads an offered
//! file, a piece at a time.
//!
//! A device can only read what was offered to it: each offer has a random token, and the bridge
//! keeps the path behind it. So what a device can open is what is on the screen it looks at - no
//! path a device sends is ever opened. Offers outlive the device's session (the newest
//! [`MAX_OFFERS`] are kept), so that a download goes on once a dropped link is back.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::crypto::random_bytes;
use crate::wire::encode;

/// The most files one `file.find` offers.
const MAX_FOUND: usize = 30;
/// The most words looked up on the file system per `file.find` (a full screen of text has a
/// couple of thousand).
const MAX_LOOKUPS: usize = 3000;
/// Offers kept, for all the devices together (the oldest go first): a screen's, and those of
/// the messages of a few long Claude sessions.
const MAX_OFFERS: usize = 4096;
/// The biggest piece `file.read` gives (it travels as base64, in one message).
pub const MAX_READ: usize = 256 * 1024;
/// How much of a file without a known extension is read to tell whether it is text.
const SNIFF: usize = 4096;
const MAX_WORD: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
    Text,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Video => "video",
            Kind::Text => "text",
        }
    }
}

/// A word on the screen that may be a path: where it is (row, and columns in characters, the
/// end excluded) and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

/// The words of the screen that may be paths: runs of non blank characters, and quoted
/// strings (which may have spaces), with what surrounds paths in terminals taken off -
/// brackets, quotes, punctuation, `file://`, and grep's and compilers' `:line:column`.
pub fn words(lines: &[String]) -> Vec<Word> {
    let mut found = vec![];
    for (row, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        // quoted strings, with spaces in them
        for quote in ['\'', '"'] {
            let mut open: Option<usize> = None;
            for (i, c) in chars.iter().enumerate() {
                if *c != quote {
                    continue;
                }
                match open.take() {
                    None => open = Some(i),
                    Some(from) => {
                        let text: String = chars[from + 1..i].iter().collect();
                        if text.contains(' ') {
                            push_word(&mut found, &text, row, from + 1, i);
                        }
                    },
                }
            }
        }
        // runs of non blank characters
        let mut i = 0;
        while i < chars.len() {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            let from = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            let text: String = chars[from..i].iter().collect();
            push_word(&mut found, &text, row, from, i);
        }
    }
    found
}

fn push_word(found: &mut Vec<Word>, text: &str, row: usize, start: usize, end: usize) {
    let Some((text, start, end)) = clean(text, start, end) else {
        return;
    };
    if text.chars().count() > MAX_WORD || text.contains("://") {
        return;
    }
    found.push(Word {
        text,
        row,
        start,
        end,
    });
}

/// Takes off what surrounds a path; `None` when nothing is left.
fn clean(text: &str, mut start: usize, mut end: usize) -> Option<(String, usize, usize)> {
    let mut text: &str = text;
    if let Some(rest) = text.strip_prefix("file://") {
        text = rest;
        start += 7;
    }
    // (a `key=value`, eg. `--output=out.png`, or `path:` in a listing)
    if let Some((key, value)) = text.split_once('=') {
        if !key.contains('/') && !value.is_empty() {
            start += key.chars().count() + 1;
            text = value;
        }
    }
    // (`Update(src/main.rs)`, `open(a.png)`)
    if let Some((before, after)) = text.rsplit_once('(') {
        if !before.is_empty() && !after.is_empty() {
            start += before.chars().count() + 1;
            text = after;
        }
    }
    let leading: &[char] = &['(', '[', '{', '<', '\'', '"', '`', ','];
    let trailing: &[char] = &[
        ')', ']', '}', '>', '\'', '"', '`', ',', '.', ';', ':', '!', '?',
    ];
    loop {
        let before = text;
        if let Some(rest) = text.strip_prefix(leading) {
            text = rest;
            start += 1;
        }
        if let Some(rest) = text.strip_suffix(trailing) {
            text = rest;
            end -= 1;
        }
        // `src/main.rs:12` and `src/main.rs:12:5`
        if let Some((path, number)) = text.rsplit_once(':') {
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) && !path.is_empty()
            {
                end -= number.chars().count() + 1;
                text = path;
            }
        }
        if text == before {
            break;
        }
    }
    if text.is_empty() || text == "." || text == ".." || text == "~" || text == "/" {
        return None;
    }
    Some((text.to_owned(), start, end))
}

/// Where a word points, as the pane sees it: `~` is the home folder, and a relative path is in
/// the pane's folder (`cwd`).
pub fn resolve(text: &str, cwd: Option<&Path>, home: &Path) -> Option<PathBuf> {
    if text == "~" {
        return None;
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return Some(home.join(rest));
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return Some(path.to_owned());
    }
    // (git's `a/` and `b/` in diffs are tried as well, see `candidates`)
    cwd.map(|cwd| cwd.join(path))
}

/// The paths a word may stand for, most likely first.
fn candidates(text: &str, cwd: Option<&Path>, home: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = resolve(text, cwd, home).into_iter().collect();
    for prefix in ["a/", "b/"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            paths.extend(resolve(rest, cwd, home));
        }
    }
    paths
}

const IMAGES: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("ico", "image/x-icon"),
    ("wbmp", "image/vnd.wap.wbmp"),
];

const VIDEOS: &[(&str, &str)] = &[
    ("mp4", "video/mp4"),
    ("m4v", "video/x-m4v"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
    ("3gp", "video/3gpp"),
    ("avi", "video/x-msvideo"),
    ("ts", "video/mp2t"),
];

/// Extensions that are not text however they start (so they are not sniffed).
const BINARY: &[&str] = &[
    "zip", "gz", "tgz", "xz", "bz2", "zst", "7z", "rar", "tar", "pdf", "exe", "dll", "so", "dylib",
    "a", "o", "rlib", "wasm", "class", "jar", "pyc", "bin", "dmg", "iso", "mp3", "wav", "flac",
    "ogg", "m4a", "aac", "ttf", "otf", "woff", "woff2", "sqlite", "db", "psd", "tiff", "tif",
    "svgz",
];

/// What kind of file this is (and its media type), if it is one a device can show.
pub fn kind_of(path: &Path) -> Option<(Kind, &'static str)> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if let Some(extension) = extension.as_deref() {
        if let Some((_, mime)) = IMAGES.iter().find(|(e, _)| *e == extension) {
            return Some((Kind::Image, mime));
        }
        // (`.ts` is TypeScript more often than a video stream: sniffed below, and a video
        // stream is not text)
        if extension != "ts" {
            if let Some((_, mime)) = VIDEOS.iter().find(|(e, _)| *e == extension) {
                return Some((Kind::Video, mime));
            }
        }
        if BINARY.contains(&extension) {
            return None;
        }
    }
    if looks_like_text(path) {
        return Some((Kind::Text, "text/plain; charset=utf-8"));
    }
    if extension.as_deref() == Some("ts") {
        return Some((Kind::Video, "video/mp2t"));
    }
    None
}

/// Whether a file starts like text: UTF-8 (a character cut off at the end aside), no NULs.
fn looks_like_text(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buffer = vec![0u8; SNIFF];
    let mut read = 0;
    while read < SNIFF {
        match file.read(&mut buffer[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return false,
        }
    }
    let bytes = &buffer[..read];
    if bytes.contains(&0) {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        // (only a character cut off by the end of what was read)
        Err(e) => e.error_len().is_none() && read == SNIFF,
    }
}

/// A file offered to a device.
#[derive(Debug, Clone)]
struct Offer {
    device: String,
    path: PathBuf,
    order: u64,
}

#[derive(Default)]
struct OffersInner {
    by_token: HashMap<String, Offer>,
    by_path: HashMap<(String, PathBuf), String>,
    next: u64,
}

/// The offers made, by token.
#[derive(Clone, Default)]
pub struct Offers {
    inner: Arc<Mutex<OffersInner>>,
}

impl Offers {
    fn offer(&self, device: &str, path: &Path) -> String {
        let mut guard = self.inner.lock().expect("not poisoned");
        let inner = &mut *guard;
        inner.next += 1;
        let order = inner.next;
        // (the same file offered again keeps its token)
        let key = (device.to_owned(), path.to_owned());
        if let Some(token) = inner.by_path.get(&key) {
            let token = token.clone();
            if let Some(offer) = inner.by_token.get_mut(&token) {
                offer.order = order;
            }
            return token;
        }
        let token = encode(&random_bytes::<18>()).replace(['+', '/', '='], "");
        inner.by_token.insert(
            token.clone(),
            Offer {
                device: device.to_owned(),
                path: path.to_owned(),
                order,
            },
        );
        inner.by_path.insert(key, token.clone());
        if inner.by_token.len() > MAX_OFFERS {
            if let Some(oldest) = inner
                .by_token
                .iter()
                .min_by_key(|(_, o)| o.order)
                .map(|(t, _)| t.clone())
            {
                if let Some(offer) = inner.by_token.remove(&oldest) {
                    inner.by_path.remove(&(offer.device, offer.path));
                }
            }
        }
        token
    }

    fn path(&self, device: &str, token: &str) -> Option<PathBuf> {
        let guard = self.inner.lock().expect("not poisoned");
        guard
            .by_token
            .get(token)
            .filter(|o| o.device == device)
            .map(|o| o.path.clone())
    }
}

/// Finds the files on a screen and offers them to `device`: nearest to where it was pressed
/// (`at`: row and column) first. For `file.find`.
pub fn find(
    offers: &Offers,
    device: &str,
    lines: &[String],
    at: Option<(usize, usize)>,
    cwd: Option<&Path>,
    home: &Path,
) -> Vec<Value> {
    let mut words = words(lines);
    let distance = |word: &Word| match at {
        Some((row, column)) => {
            let across = if column < word.start {
                word.start - column
            } else if column >= word.end {
                column + 1 - word.end
            } else {
                0
            };
            (row.abs_diff(word.row), across)
        },
        None => (lines.len() - word.row, word.start),
    };
    words.sort_by_key(|word| distance(word));
    offer_words(offers, device, &words, cwd, home, MAX_FOUND, |word| {
        at.map_or(false, |_| distance(word) == (0, 0))
    })
}

/// The files a message mentions (eg. Claude's answer), in the order it mentions them, offered
/// to `device`. Only words that look like paths count - with a folder or an extension - since
/// prose has plenty of words that happen to be file names.
pub fn find_in_text(
    offers: &Offers,
    device: &str,
    text: &str,
    cwd: Option<&Path>,
    home: &Path,
    max: usize,
) -> Vec<Value> {
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let words: Vec<Word> = words(&lines)
        .into_iter()
        .filter(|word| {
            let text = word.text.as_str();
            text.contains('/')
                || text.contains('\\')
                || Path::new(text).extension().is_some_and(|e| {
                    let e = e.to_string_lossy();
                    !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric())
                })
        })
        .collect();
    offer_words(offers, device, &words, cwd, home, max, |_| false)
}

/// Offers the files the words are (the first `max` that are files a device can show).
fn offer_words(
    offers: &Offers,
    device: &str,
    words: &[Word],
    cwd: Option<&Path>,
    home: &Path,
    max: usize,
    under: impl Fn(&Word) -> bool,
) -> Vec<Value> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut found = vec![];
    let mut lookups = 0;
    for word in words {
        if found.len() >= max || lookups >= MAX_LOOKUPS {
            break;
        }
        for path in candidates(&word.text, cwd, home) {
            lookups += 1;
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            if !seen.insert(path.clone()) {
                break;
            }
            let Some((kind, mime)) = kind_of(&path) else {
                break;
            };
            let token = offers.offer(device, &path);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            found.push(json!({
                "token": token,
                "name": name,
                "text": word.text,
                "path": path.to_string_lossy(),
                "kind": kind.name(),
                "mime": mime,
                "size": metadata.len(),
                "row": word.row,
                "column": word.start,
                "under": under(word),
            }));
            break;
        }
    }
    found
}

/// A piece of an offered file, for `file.read`: `{data, size, eof}` (`data` in base64).
pub fn read(
    offers: &Offers,
    device: &str,
    token: &str,
    offset: u64,
    length: usize,
) -> Result<Value> {
    let path = offers
        .path(device, token)
        .ok_or_else(|| anyhow!("no such file (look for it again)"))?;
    if length == 0 || length > MAX_READ {
        bail!("length: expected 1 to {}", MAX_READ);
    }
    let mut file =
        std::fs::File::open(&path).map_err(|e| anyhow!("cannot open {}: {}", path.display(), e))?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(offset))?;
    let mut buffer = vec![0u8; length];
    let mut read = 0;
    while read < length {
        match file.read(&mut buffer[read..])? {
            0 => break,
            n => read += n,
        }
    }
    buffer.truncate(read);
    Ok(json!({"data": encode(&buffer), "size": size, "eof": offset + read as u64 >= size}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    fn texts(lines: &[String]) -> Vec<String> {
        words(lines).into_iter().map(|w| w.text).collect()
    }

    #[test]
    fn words_lose_what_surrounds_paths() {
        let found = texts(&lines(
            "src/main.rs:12:5: error Update(lib/a.rs)\n(see ./out/plot.png) \"my file.txt\" file:///tmp/a.mp4, --out=x.png",
        ));
        for expected in [
            "src/main.rs",
            "lib/a.rs",
            "./out/plot.png",
            "my file.txt",
            "/tmp/a.mp4",
            "x.png",
        ] {
            assert!(
                found.contains(&expected.to_owned()),
                "{expected} in {found:?}"
            );
        }
        assert!(!texts(&lines("https://example.com/a.png"))
            .iter()
            .any(|w| w.contains("example")));
    }

    #[test]
    fn words_know_where_they_are() {
        let found = words(&lines("ls\n  ab.png  'c d.jpg'"));
        let ab = found.iter().find(|w| w.text == "ab.png").unwrap();
        assert_eq!((ab.row, ab.start, ab.end), (1, 2, 8));
        let cd = found.iter().find(|w| w.text == "c d.jpg").unwrap();
        assert_eq!((cd.row, cd.start, cd.end), (1, 11, 18));
    }

    #[test]
    fn paths_resolve_like_the_shell() {
        let home = Path::new("/home/me");
        let cwd = Path::new("/work");
        assert_eq!(
            resolve("~/a.png", Some(cwd), home).unwrap(),
            Path::new("/home/me/a.png")
        );
        assert_eq!(
            resolve("b/c.png", Some(cwd), home).unwrap(),
            Path::new("/work/b/c.png")
        );
        assert_eq!(resolve("b/c.png", None, home), None);
        #[cfg(unix)]
        assert_eq!(
            resolve("/x/y.mp4", Some(cwd), home).unwrap(),
            Path::new("/x/y.mp4")
        );
    }

    #[test]
    fn files_are_found_and_offered_nearest_first() {
        let dir = std::env::temp_dir().join(format!("zellij-remote-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("notes.md"), "# hello\n").unwrap();
        std::fs::write(dir.join("sub/shot.png"), [0x89, b'P', b'N', b'G', 0]).unwrap();
        std::fs::write(dir.join("blob"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(dir.join("README"), "plain text, no extension").unwrap();
        let screen = lines("$ ls\nnotes.md  blob  README  missing.png\n$ open sub/shot.png");
        let offers = Offers::default();
        let found = find(
            &offers,
            "d1",
            &screen,
            Some((2, 10)),
            Some(&dir),
            Path::new("/nowhere"),
        );
        let names: Vec<&str> = found.iter().map(|f| f["name"].as_str().unwrap()).collect();
        // the binary and the missing file are not offered; the one pressed comes first
        assert_eq!(names, ["shot.png", "notes.md", "README"]);
        assert_eq!(found[0]["kind"], "image");
        assert_eq!(found[0]["under"], true);
        assert_eq!(found[1]["kind"], "text");
        assert_eq!(found[1]["under"], false);

        // offered to that device only, and read in pieces
        let token = found[1]["token"].as_str().unwrap();
        assert!(read(&offers, "d2", token, 0, 10).is_err());
        let piece = read(&offers, "d1", token, 2, 3).unwrap();
        assert_eq!(piece["data"], encode(b"hel"));
        assert_eq!(piece["size"], 8);
        assert_eq!(piece["eof"], false);
        assert_eq!(read(&offers, "d1", token, 5, 100).unwrap()["eof"], true);
        assert!(read(&offers, "d1", token, 0, MAX_READ + 1).is_err());
        assert!(read(&offers, "d1", "made-up", 0, 10).is_err());
        // the same file keeps its token
        let again = find(
            &offers,
            "d1",
            &screen,
            None,
            Some(&dir),
            Path::new("/nowhere"),
        );
        assert!(again.iter().any(|f| f["token"] == token));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kinds_come_from_extensions_or_contents() {
        assert_eq!(
            kind_of(Path::new("/nope/a.JPG")).map(|k| k.0),
            Some(Kind::Image)
        );
        assert_eq!(
            kind_of(Path::new("/nope/a.mov")).map(|k| k.0),
            Some(Kind::Video)
        );
        assert_eq!(kind_of(Path::new("/nope/a.zip")), None);
    }
}
