use remoru_client::view::thread::file_edit_fields;

#[test]
fn file_edit_counts_are_separate_from_paths_with_spaces() {
    assert_eq!(
        file_edit_fields("src/a file.rs  +12 −2"),
        Some(("src/a file.rs", "+12", "−2"))
    );
    assert_eq!(file_edit_fields("not a file edit"), None);
}

#[test]
fn command_cards_do_not_mislabel_other_tools() {
    use remoru_client::view::thread::is_command_tool;
    assert!(is_command_tool("bash  npm test"));
    assert!(is_command_tool("  $ npm test"));
    assert!(!is_command_tool("read  src/main.rs"));
}
