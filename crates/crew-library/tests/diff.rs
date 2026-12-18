use crew_library::{Line, diff_counts, line_diff};

fn same(s: &str) -> Line {
    Line::Same(s.into())
}
fn added(s: &str) -> Line {
    Line::Added(s.into())
}
fn removed(s: &str) -> Line {
    Line::Removed(s.into())
}

#[test]
fn identical_texts_are_all_same() {
    let text = "# A\n\nb\n";
    assert_eq!(line_diff(text, text), [same("# A"), same(""), same("b")]);
}

#[test]
fn a_replaced_line_is_removed_then_added() {
    assert_eq!(
        line_diff("a\nb\nc", "a\nB\nc"),
        [same("a"), removed("b"), added("B"), same("c")]
    );
}

#[test]
fn counts_match_board_six() {
    let old = "## How you work\n- Read the diff first.\n- Look for injection.\n- Rank each finding.\n- Suggest fixes in a list.\n";
    let new = "## How you work\n- Read the diff first.\n- Look for injection, broken auth,\n  unsafe deserialization and missing input checks.\n- Rank each finding.\n- Suggest the smallest fix. Do not\n  rewrite code you were not asked to change.\n";
    let lines = line_diff(old, new);
    assert_eq!(diff_counts(&lines), (4, 2));
}

#[test]
fn empty_to_text_is_all_added() {
    assert_eq!(line_diff("", "a\nb"), [added("a"), added("b")]);
}

#[test]
fn blank_lines_and_trailing_newlines_do_not_invent_changes() {
    assert!(
        line_diff("a\n\nb\n", "a\n\nb")
            .iter()
            .all(|l| matches!(l, Line::Same(_)))
    );
    assert!(
        line_diff("a\r\nb\r\n", "a\nb\n")
            .iter()
            .all(|l| matches!(l, Line::Same(_)))
    );
}
