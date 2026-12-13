use super::*;
use std::fs;

/// Held by the tests that turn path detection on (it is a global setting).
static MODE_LOCK: Mutex<()> = Mutex::new(());

/// A folder with `src/main.rs`, `my dir/notes.txt` and `Cargo.toml` in it.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src").join("main.rs"), "").unwrap();
    fs::create_dir_all(dir.path().join("my dir")).unwrap();
    fs::write(dir.path().join("my dir").join("notes.txt"), "").unwrap();
    fs::write(dir.path().join("Cargo.toml"), "").unwrap();
    dir
}

/// (matched text, path relative to `cwd`, is_dir, line, column) of each path in `text`
fn scan(text: &str, cwd: &Path) -> Vec<(String, PathBuf, bool, Option<usize>, Option<usize>)> {
    let mut candidates = HashMap::new();
    scan_line(text, &[cwd.to_path_buf()], &mut candidates)
        .into_iter()
        .map(|hit| {
            (
                text[hit.start..hit.end].to_owned(),
                hit.path
                    .path
                    .strip_prefix(cwd)
                    .map(Path::to_path_buf)
                    .unwrap_or(hit.path.path.clone()),
                hit.path.is_dir,
                hit.path.line,
                hit.path.column,
            )
        })
        .collect()
}

fn normalized(path: &Path) -> PathBuf {
    resolve(&path.display().to_string(), None).unwrap()
}

#[test]
fn finds_relative_file_with_line_and_column() {
    let project = project();
    let cwd = normalized(project.path());
    assert_eq!(
        scan("error: --> src/main.rs:12:5", &cwd),
        vec![(
            "src/main.rs:12:5".to_owned(),
            PathBuf::from("src").join("main.rs"),
            false,
            Some(12),
            Some(5)
        )]
    );
}

#[test]
fn finds_folders_and_bare_file_names() {
    let project = project();
    let cwd = normalized(project.path());
    assert_eq!(
        scan("Cargo.toml  src  target", &cwd),
        vec![
            (
                "Cargo.toml".to_owned(),
                PathBuf::from("Cargo.toml"),
                false,
                None,
                None
            ),
            ("src".to_owned(), PathBuf::from("src"), true, None, None),
        ]
    );
}

#[test]
fn leaves_out_surrounding_punctuation() {
    let project = project();
    let cwd = normalized(project.path());
    let found = scan("(see [src/main.rs]), or ./Cargo.toml.", &cwd);
    let texts: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(texts, vec!["src/main.rs", "./Cargo.toml"]);
    assert_eq!(found[1].1, PathBuf::from("Cargo.toml"));
}

#[test]
fn grep_output_keeps_only_the_line_number() {
    let project = project();
    let cwd = normalized(project.path());
    assert_eq!(
        scan("src/main.rs:3:fn main() {", &cwd),
        vec![(
            "src/main.rs:3".to_owned(),
            PathBuf::from("src").join("main.rs"),
            false,
            Some(3),
            None
        )]
    );
}

#[test]
fn msvc_style_location() {
    let project = project();
    let cwd = normalized(project.path());
    assert_eq!(
        scan("src\\main.rs(7,2): error C2065", &cwd)
            .into_iter()
            .map(|f| (f.0, f.3, f.4))
            .collect::<Vec<_>>(),
        if cfg!(windows) {
            vec![("src\\main.rs(7,2)".to_owned(), Some(7), Some(2))]
        } else {
            // a backslash is part of a file name elsewhere
            vec![]
        }
    );
}

#[test]
fn quoted_path_with_spaces() {
    let project = project();
    let cwd = normalized(project.path());
    assert_eq!(
        scan("wrote 'my dir/notes.txt' ok", &cwd),
        vec![(
            "my dir/notes.txt".to_owned(),
            PathBuf::from("my dir").join("notes.txt"),
            false,
            None,
            None
        )]
    );
}

#[test]
fn absolute_paths_and_parent_folders() {
    let project = project();
    let cwd = normalized(project.path());
    let src = cwd.join("src");
    let absolute = cwd.join("Cargo.toml").display().to_string();
    let found = scan(&format!("{} ../Cargo.toml", absolute), &src);
    let paths: Vec<PathBuf> = found.into_iter().map(|f| f.1).collect();
    assert_eq!(paths, vec![cwd.join("Cargo.toml"), cwd.join("Cargo.toml")]);
}

#[test]
fn ignores_what_is_not_a_path_that_exists() {
    let project = project();
    let cwd = normalized(project.path());
    assert!(scan(
        "missing.rs https://example.com/src --src -rw-r--r-- 1.2.3 42 . .. nul CON aux.txt",
        &cwd
    )
    .is_empty());
}

#[test]
fn relative_paths_need_a_working_directory() {
    let mut candidates = HashMap::new();
    assert!(scan_line("Cargo.toml src/main.rs", &[], &mut candidates).is_empty());
}

#[test]
fn shell_arguments_are_quoted_when_needed() {
    assert_eq!(
        shell_argument(Path::new("/home/me/src")),
        "/home/me/src".to_owned()
    );
    assert_eq!(
        shell_argument(Path::new("/home/me/my dir")),
        "'/home/me/my dir'".to_owned()
    );
    assert_eq!(
        shell_argument(Path::new("/home/me/it's")),
        "\"/home/me/it's\"".to_owned()
    );
}

#[test]
fn locations_are_split_from_paths() {
    assert_eq!(split_location("a.rs"), (4, None, None, 0));
    assert_eq!(split_location("a.rs:10"), (4, Some(10), None, 3));
    assert_eq!(split_location("a.rs:10:3"), (4, Some(10), Some(3), 5));
    assert_eq!(split_location("C:\\a.rs:10"), (7, Some(10), None, 3));
    assert_eq!(split_location("a.rs(10,3)"), (4, Some(10), Some(3), 6));
    assert_eq!(split_location("a.rs:x"), (4, None, None, 0));
}

#[test]
fn editors_open_at_the_line() {
    *EDITOR.lock().unwrap() = Some("nvim".to_owned());
    let path = DetectedPath {
        path: PathBuf::from("/p/src/main.rs"),
        is_dir: false,
        line: Some(12),
        column: Some(5),
    };
    match open_command(&path) {
        OpenCommand::Pane(command, title) => {
            assert_eq!(command.command, PathBuf::from("nvim"));
            assert_eq!(
                command.args,
                vec![
                    "+call cursor(12, 5)".to_owned(),
                    PathBuf::from("/p/src/main.rs").display().to_string()
                ]
            );
            assert_eq!(command.cwd, Some(PathBuf::from("/p/src")));
            assert_eq!(title, "main.rs");
        },
        other => panic!("nvim should open in a pane, got {:?}", other),
    }
    *EDITOR.lock().unwrap() = Some("code --reuse-window".to_owned());
    match open_command(&path) {
        OpenCommand::Detached(command) => {
            assert_eq!(command.command, PathBuf::from("code"));
            assert_eq!(
                command.args,
                vec![
                    "--reuse-window".to_owned(),
                    "--goto".to_owned(),
                    format!("{}:12:5", PathBuf::from("/p/src/main.rs").display())
                ]
            );
        },
        other => panic!("code should open detached, got {:?}", other),
    }
    *EDITOR.lock().unwrap() = None;
}

fn terminal_pane(terminal_id: u32, rows: usize) -> crate::panes::TerminalPane {
    use crate::panes::kitty_graphics::KittyImageStore;
    use crate::panes::sixel::SixelImageStore;
    use crate::panes::LinkHandler;
    use std::cell::RefCell;
    use zellij_utils::data::{Palette, Style};
    use zellij_utils::pane_size::PaneGeom;

    let mut size = PaneGeom::default();
    size.cols.set_inner(80);
    size.rows.set_inner(rows);
    crate::panes::TerminalPane::new(
        terminal_id,
        size,
        Style::default(),
        0,
        String::new(),
        Rc::new(RefCell::new(LinkHandler::new())),
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(SixelImageStore::default())),
        Rc::new(RefCell::new(KittyImageStore::default())),
        Rc::new(RefCell::new(Palette::default())),
        Rc::new(RefCell::new(HashMap::new())),
        None,
        None,
        false,
        true,
        true,
        true,
        false,
        None,
    )
}

#[test]
fn jumps_through_the_scrollback() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let terminal_id = 990_001;
    cwd_changed(terminal_id, cwd.clone());
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);

    let mut pane = terminal_pane(terminal_id, 10);
    let mut output = String::new();
    for i in 1..=30 {
        if i == 3 || i == 24 || i == 29 {
            output.push_str(&format!("warning at src/main.rs:{}:1\r\n", i));
        } else {
            output.push_str(&format!("line {}\r\n", i));
        }
    }
    pane.handle_pty_bytes(output.into_bytes());
    let line_of_selected =
        |pane: &mut crate::panes::TerminalPane| pane.detected_path().and_then(|path| path.line);

    // without a selection, the last path on screen is the one that is acted on
    assert_eq!(line_of_selected(&mut pane), Some(29));
    assert!(pane.move_to_detected_path(SearchDirection::Up));
    assert_eq!(line_of_selected(&mut pane), Some(29));
    assert!(!pane.is_scrolled());
    assert!(pane.move_to_detected_path(SearchDirection::Up));
    assert_eq!(line_of_selected(&mut pane), Some(24));
    assert!(!pane.is_scrolled());
    // the next one up is in the scrollback
    assert!(pane.move_to_detected_path(SearchDirection::Up));
    assert_eq!(line_of_selected(&mut pane), Some(3));
    assert!(pane.is_scrolled());
    // nothing further up: the selection stays
    assert!(!pane.move_to_detected_path(SearchDirection::Up));
    assert_eq!(line_of_selected(&mut pane), Some(3));
    // and back down
    assert!(pane.move_to_detected_path(SearchDirection::Down));
    assert_eq!(line_of_selected(&mut pane), Some(24));
    assert!(pane.move_to_detected_path(SearchDirection::Down));
    assert_eq!(line_of_selected(&mut pane), Some(29));
    assert!(!pane.move_to_detected_path(SearchDirection::Down));

    pane.clear_search();
    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn the_prompt_line_is_not_the_last_path() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let terminal_id = 990_002;
    cwd_changed(terminal_id, cwd.clone());
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);

    let mut pane = terminal_pane(terminal_id, 10);
    // the prompt shows the working directory, and the cursor is after it
    pane.handle_pty_bytes(format!("wrote Cargo.toml\r\nPS {}> ", cwd.display()).into_bytes());
    assert_eq!(
        pane.detected_path().map(|path| path.path),
        Some(cwd.join("Cargo.toml"))
    );
    assert!(pane.move_to_detected_path(SearchDirection::Up));
    assert_eq!(
        pane.detected_path().map(|path| path.path),
        Some(cwd.join("Cargo.toml"))
    );
    // going down from the top still reaches it
    assert!(pane.move_to_detected_path(SearchDirection::Down));
    assert_eq!(
        pane.detected_path().map(|path| path.path),
        Some(cwd.clone())
    );

    pane.clear_search();
    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn right_clicks_find_the_path_under_them() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let terminal_id = 990_003;
    cwd_changed(terminal_id, cwd.clone());
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);

    let mut pane = terminal_pane(terminal_id, 10);
    pane.handle_pty_bytes(b"see src/main.rs:12:5 and Cargo.toml\r\n".to_vec());
    // (not scrolled back: paths are found where they are clicked all the same)
    let at = |pane: &mut crate::panes::TerminalPane, column: u16| {
        pane.detected_path_at(&Position::new(0, column))
            .map(|path| (path.path, path.line))
    };
    let main_rs = cwd.join("src").join("main.rs");
    assert_eq!(at(&mut pane, 0), None);
    assert_eq!(at(&mut pane, 4), Some((main_rs.clone(), Some(12))));
    assert_eq!(at(&mut pane, 19), Some((main_rs, Some(12))));
    assert_eq!(at(&mut pane, 20), None);
    assert_eq!(at(&mut pane, 25), Some((cwd.join("Cargo.toml"), None)));
    assert_eq!(pane.detected_path_at(&Position::new(1, 4)), None);
    // (not with path detection off)
    MODE.store(0, Ordering::Relaxed);
    assert_eq!(at(&mut pane, 4), None);

    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn the_menu_has_the_path_and_how_to_act_on_it() {
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    *EDITOR.lock().unwrap() = Some("nvim".to_owned());
    let file = PathBuf::from("/p/my dir/main.rs");
    let path = DetectedPath {
        path: file.clone(),
        is_dir: false,
        line: Some(12),
        column: Some(5),
    };
    let args = menu_args(&path, 7, Some(InputMode::Scroll));
    let folder = PathBuf::from("/p/my dir");
    assert_eq!(args["path"], file.display().to_string());
    assert_eq!(args["location"], ":12:5");
    assert_eq!(args["is_dir"], "false");
    assert_eq!(args["pane_id"], "7");
    assert_eq!(args["cd_folder"], folder.display().to_string());
    assert_eq!(args["cd_text"], format!("cd '{}'\r", folder.display()));
    assert_eq!(args["insert_text"], format!("'{}'", file.display()));
    assert_eq!(args["return_mode"], "Scroll");
    assert_eq!(args["opener_0_label"], "Open in nvim");
    assert_eq!(
        args["opener_0_command"],
        format!("nvim\u{1f}+call cursor(12, 5)\u{1f}{}", file.display())
    );
    assert_eq!(args["opener_0_title"], "main.rs");
    let openers: usize = args["openers"].parse().unwrap();
    // (the others are the ones installed here)
    for index in 1..openers {
        assert_ne!(args[&format!("opener_{}_label", index)], "Open in nvim");
    }
    *EDITOR.lock().unwrap() = None;
}

#[test]
fn tags_are_short_and_unique() {
    assert_eq!(hint_tags(3), vec!["a", "s", "d"]);
    let tags = hint_tags(36);
    assert!(tags.iter().all(|tag| tag.len() == 1));
    let tags = hint_tags(40);
    assert!(tags.iter().all(|tag| tag.len() == 2));
    // (the first character tells most of them apart)
    assert_eq!(&tags[..3], &["aa", "sa", "da"]);
    let unique: std::collections::HashSet<&String> = tags.iter().collect();
    assert_eq!(unique.len(), 40);
}

#[test]
fn typing_a_tag_selects_its_path() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let terminal_id = 990_004;
    cwd_changed(terminal_id, cwd.clone());
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);
    let key = |c: char| KeyWithModifier::new(BareKey::Char(c));

    let mut pane = terminal_pane(terminal_id, 10);
    pane.handle_pty_bytes(b"Cargo.toml\r\nsrc/main.rs:3\r\nsrc\r\n".to_vec());
    assert!(pane.start_path_hints());
    let tags = pane.grid.path_hint_tags();
    assert_eq!(
        tags.iter().map(|(_, tag)| tag.as_str()).collect::<Vec<_>>(),
        vec!["a", "s", "d"]
    );
    assert_eq!(tags[1].0, Position::new(1, 0));
    // a character no tag starts with is ignored
    assert_eq!(pane.path_hint_key(&key('z')), HintOutcome::Hinting);
    assert_eq!(pane.path_hint_key(&key('s')), HintOutcome::Chosen);
    assert!(!pane.grid.is_hinting());
    let selected = pane.detected_path().unwrap();
    assert_eq!(selected.path, cwd.join("src").join("main.rs"));
    assert_eq!(selected.line, Some(3));

    // Esc takes the tags away, keeping the selection
    assert!(pane.start_path_hints());
    assert_eq!(
        pane.path_hint_key(&KeyWithModifier::new(BareKey::Esc)),
        HintOutcome::Cancelled
    );
    assert!(pane.grid.path_hint_tags().is_empty());

    pane.clear_search();
    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn tags_cover_the_start_of_their_paths() {
    let mut chunk = CharacterChunk::new(
        "ab\u{4e2d}cd".chars().map(TerminalCharacter::new).collect(),
        10,
        0,
    );
    // over "b" and the first half of the wide character
    overlay_tag(&mut chunk, 11, "xy");
    let text: String = chunk
        .terminal_characters
        .iter()
        .map(|c| c.character)
        .collect();
    assert_eq!(text, "axy cd");
    let width: usize = chunk.terminal_characters.iter().map(|c| c.width()).sum();
    // (as wide as before)
    assert_eq!(width, 6);
}

/// A `file://` URI of `path`, as OSC 7 and OSC 8 carry it.
fn file_uri(path: &Path) -> String {
    let path = path.display().to_string().replace('\\', "/");
    format!(
        "file://localhost/{}",
        path.trim_start_matches('/').replace(' ', "%20")
    )
}

/// What a shell with OSC 7 and OSC 133 integration prints before a command line.
fn prompt_in(dir: &Path) -> String {
    format!(
        "\u{1b}]7;{}\u{7}\u{1b}]133;A\u{7}$ \u{1b}]133;B\u{7}",
        file_uri(dir)
    )
}

/// What a shell prints after the command line `command` until its output `output`, and after
/// that.
fn command_with_output(command: &str, output: &str) -> String {
    format!(
        "{}\r\n\u{1b}]133;C\u{7}{}\u{1b}]133;D;0\u{7}",
        command, output
    )
}

#[test]
fn paths_are_looked_up_where_their_command_ran() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = normalized(elsewhere.path());
    let terminal_id = 990_005;
    // the shell is somewhere else by now
    cwd_changed(terminal_id, elsewhere.clone());
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);

    let mut pane = terminal_pane(terminal_id, 10);
    let output = [
        prompt_in(&cwd),
        command_with_output("ls", "Cargo.toml  src\r\n"),
        prompt_in(&cwd),
        command_with_output("ls src", "main.rs\r\n"),
        prompt_in(&elsewhere),
    ]
    .concat();
    pane.handle_pty_bytes(output.into_bytes());
    let at = |pane: &mut crate::panes::TerminalPane, line: isize, column: u16| {
        pane.detected_path_at(&Position::new(line as i32, column))
            .map(|path| path.path)
    };
    // in the working directory of the command
    assert_eq!(at(&mut pane, 1, 0), Some(cwd.join("Cargo.toml")));
    assert_eq!(at(&mut pane, 1, 12), Some(cwd.join("src")));
    // in the folder in the command line
    assert_eq!(at(&mut pane, 3, 0), Some(cwd.join("src").join("main.rs")));
    // and in the command line itself
    assert_eq!(at(&mut pane, 2, 5), Some(cwd.join("src")));

    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn paths_are_looked_up_in_the_folder_of_their_header() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = normalized(elsewhere.path());
    let terminal_id = 990_006;
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);

    // ls -R (without shell integration)
    cwd_changed(terminal_id, cwd.clone());
    let mut pane = terminal_pane(terminal_id, 10);
    pane.handle_pty_bytes(b".:\r\nCargo.toml  src\r\n\r\n./src:\r\nmain.rs\r\n".to_vec());
    let at = |pane: &mut crate::panes::TerminalPane, line: isize, column: u16| {
        pane.detected_path_at(&Position::new(line as i32, column))
            .map(|path| path.path)
    };
    assert_eq!(at(&mut pane, 1, 0), Some(cwd.join("Cargo.toml")));
    assert_eq!(at(&mut pane, 4, 0), Some(cwd.join("src").join("main.rs")));

    // Get-ChildItem, with an absolute folder in its header
    cwd_changed(terminal_id, elsewhere.clone());
    let mut pane = terminal_pane(terminal_id, 10);
    let src = cwd.join("src");
    pane.handle_pty_bytes(
        format!(
            "\r\n    Directory: {}\r\n\r\nMode    Length Name\r\n----    ------ ----\r\n-a---        0 main.rs\r\n",
            src.display()
        )
        .into_bytes(),
    );
    assert_eq!(at(&mut pane, 5, 15), Some(src.join("main.rs")));

    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn file_hyperlinks_are_the_path_they_link_to() {
    use crate::tab::Pane;

    let project = project();
    let cwd = normalized(project.path());
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = normalized(elsewhere.path());
    let terminal_id = 990_007;
    cwd_changed(terminal_id, elsewhere.clone());
    let _mode_lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_mode = MODE.swap(1, Ordering::Relaxed);

    let mut pane = terminal_pane(terminal_id, 10);
    let main_rs = cwd.join("src").join("main.rs");
    pane.handle_pty_bytes(
        format!(
            "\u{1b}]8;;{}\u{1b}\\main.rs\u{1b}]8;;\u{1b}\\  \u{1b}]8;;https://example.com\u{1b}\\Cargo.toml\u{1b}]8;;\u{1b}\\\r\n",
            file_uri(&main_rs)
        )
        .into_bytes(),
    );
    let at = |pane: &mut crate::panes::TerminalPane, column: u16| {
        pane.detected_path_at(&Position::new(0, column))
            .map(|path| path.path)
    };
    assert_eq!(at(&mut pane, 0), Some(main_rs.clone()));
    assert_eq!(at(&mut pane, 6), Some(main_rs));
    // (not other links, nor a name that is not in the working directory)
    assert_eq!(at(&mut pane, 9), None);

    MODE.store(previous_mode, Ordering::Relaxed);
    terminal_closed(terminal_id);
}

#[test]
fn the_words_of_a_command_line_that_can_be_folders() {
    assert_eq!(
        command_words("ls -la \"my dir\" src/*.rs --color=auto ~/x; cd foo && gci -Path bar *.md"),
        vec!["ls", "my dir", "src/", "auto", "~/x", "cd", "foo", "gci", "bar"]
    );
}

#[test]
fn what_is_a_folder_header() {
    assert_eq!(directory_header("./src/foo:"), Some("./src/foo"));
    assert_eq!(directory_header("my dir:"), Some("my dir"));
    assert_eq!(
        directory_header("    Directory: C:\\src  "),
        Some("C:\\src")
    );
    assert_eq!(directory_header(" Directory of C:\\src"), Some("C:\\src"));
    assert_eq!(directory_header("error: expected one of:"), None);
    assert_eq!(directory_header("::"), None);
    assert_eq!(directory_header("src"), None);
}

#[test]
fn relative_paths_are_in_the_first_folder_they_exist_in() {
    let project = project();
    let cwd = normalized(project.path());
    let src = cwd.join("src");
    let mut candidates = HashMap::new();
    let bases = [src.clone(), cwd.clone()];
    let found: Vec<PathBuf> = scan_line("main.rs Cargo.toml src", &bases, &mut candidates)
        .into_iter()
        .map(|hit| hit.path.path)
        .collect();
    assert_eq!(
        found,
        vec![src.join("main.rs"), cwd.join("Cargo.toml"), src.clone()]
    );
}

#[test]
fn the_pointer_turns_into_a_hand_over_a_path_once_and_back_once() {
    // (a client id no other test uses: the state is shared)
    let client = 4242;
    assert_eq!(pointer_change(client, false), None);
    assert_eq!(pointer_change(client, true), Some("\u{1b}]22;pointer\u{1b}\\"));
    assert_eq!(pointer_change(client, true), None);
    assert_eq!(pointer_change(client, false), Some("\u{1b}]22;\u{1b}\\"));
    assert_eq!(pointer_change(client, false), None);
}
