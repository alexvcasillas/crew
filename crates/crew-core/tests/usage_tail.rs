use std::fs;
use std::io::Write;
use std::path::Path;

use crew_core::usage::{Tail, read_tail};

fn append(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn read(path: &Path, from: Option<crew_core::usage::FileCursor>, max: usize) -> Tail {
    read_tail(path, from, max).unwrap()
}

#[test]
fn reads_only_complete_lines() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    append(&p, b"a\nb\nc");
    let t = read(&p, None, 1024);
    assert_eq!(t.lines, vec![b"a".to_vec(), b"b".to_vec()]);
    assert_eq!(t.cursor.offset, 4);
    assert!(!t.reset);
    append(&p, b"d\n");
    let t = read(&p, Some(t.cursor), 1024);
    assert_eq!(t.lines, vec![b"cd".to_vec()]);
    assert!(t.at_eof);
}

#[test]
fn resumes_from_the_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    append(&p, b"one\ntwo\n");
    let first = read(&p, None, 1024);
    append(&p, b"three\n");
    let second = read(&p, Some(first.cursor), 1024);
    assert_eq!(first.lines, vec![b"one".to_vec(), b"two".to_vec()]);
    assert_eq!(second.lines, vec![b"three".to_vec()]);
    let third = read(&p, Some(second.cursor), 1024);
    assert!(third.lines.is_empty());
    assert_eq!(third.cursor, second.cursor);
}

#[test]
fn a_shorter_file_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    append(&p, &[b'x'; 99]);
    append(&p, b"\n");
    let first = read(&p, None, 1024);
    assert_eq!(first.cursor.offset, 100);
    let f = fs::OpenOptions::new().write(true).open(&p).unwrap();
    f.set_len(0).unwrap();
    drop(f);
    append(&p, b"123456789\n");
    let t = read(&p, Some(first.cursor), 1024);
    assert!(t.reset);
    assert_eq!(t.lines, vec![b"123456789".to_vec()]);
}

#[test]
fn a_replaced_file_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    let keep = dir.path().join("keep");
    append(&p, b"old\n");
    let first = read(&p, None, 1024);
    fs::rename(&p, &keep).unwrap();
    append(&p, b"new\n");
    let t = read(&p, Some(first.cursor), 1024);
    assert_ne!(t.cursor.inode, first.cursor.inode);
    assert!(t.reset);
    assert_eq!(t.lines, vec![b"new".to_vec()]);
}

#[test]
fn a_long_line_comes_back_whole() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    let long = vec![b'y'; 40 * 1024];
    append(&p, &long);
    append(&p, b"\n");
    let t = read(&p, None, 1024);
    assert_eq!(t.lines, vec![long]);
    assert_eq!(t.cursor.offset, 40 * 1024 + 1);
}

#[test]
fn the_limit_cuts_a_read_short() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    for _ in 0..3 {
        append(&p, &[b'z'; 599]);
        append(&p, b"\n");
    }
    let t = read(&p, None, 1024);
    assert!(!t.at_eof);
    assert_eq!(t.lines.len(), 1);
    let rest = read(&p, Some(t.cursor), 4096);
    assert_eq!(rest.lines.len(), 2);
    assert!(rest.at_eof);
}

#[test]
fn crlf_and_empty_lines() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.jsonl");
    append(&p, b"a\r\n\r\nb\n");
    let t = read(&p, None, 1024);
    assert_eq!(t.lines, vec![b"a".to_vec(), b"b".to_vec()]);
}
