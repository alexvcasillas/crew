use crew_library::{estimate_tokens, format_tokens, split_front, version_at_least};

#[test]
fn front_matter_reads_flat_pairs_and_body() {
    let text = "---\nname: \"Forge\"\nrole: 'Engineer'\nemoji: 🔨\n---\n# Body\n\nkeep: this\n";
    let (pairs, body) = split_front(text).unwrap();
    assert_eq!(
        pairs,
        vec![
            ("name".to_string(), "Forge".to_string()),
            ("role".to_string(), "Engineer".to_string()),
            ("emoji".to_string(), "🔨".to_string()),
        ]
    );
    assert_eq!(body, "# Body\n\nkeep: this\n");
}

#[test]
fn front_matter_refuses_duplicates_nesting_and_no_close() {
    assert!(split_front("---\nname: a\nname: b\n---\n").is_err());
    assert!(split_front("---\nname: a\n  nested: b\n---\n").is_err());
    assert!(split_front("---\nname: a\nno colon here\n---\n").is_err());
    assert!(split_front("---\nname: a\n").is_err());
    assert!(split_front("no front matter").is_err());
}

#[test]
fn tokens_are_chars_over_four_rounded_up() {
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens(&"é".repeat(12_000)), 3000);
}

#[test]
fn tokens_read_as_k() {
    assert_eq!(format_tokens(999), "999");
    assert_eq!(format_tokens(6000), "6k");
    assert_eq!(format_tokens(1400), "1.4k");
    assert_eq!(format_tokens(7100), "7.1k");
}

#[test]
fn min_crew_compares_dotted_numbers() {
    assert!(version_at_least("0.1.0", "0.1.0"));
    assert!(!version_at_least("0.2.0", "0.10.0"));
    assert!(version_at_least("1", "0.9.9"));
    assert!(!version_at_least("0.1.0", "x"));
}
