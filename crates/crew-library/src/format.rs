use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError(pub String);

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FormatError {}

pub type FrontMatter = Vec<(String, String)>;

pub fn split_front(text: &str) -> Result<(FrontMatter, &str), FormatError> {
    let err = |m: &str| Err(FormatError(m.to_string()));
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return err("missing front matter: the file must start with `---`");
    };
    let mut pairs: FrontMatter = Vec::new();
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end_matches(['\n', '\r']);
        if line == "---" {
            return Ok((pairs, &rest[offset..]));
        }
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            return err(&format!(
                "nested front matter is not allowed: `{}`",
                line.trim()
            ));
        }
        let Some((key, value)) = line.split_once(':') else {
            return err(&format!("front matter line has no `key: value`: `{line}`"));
        };
        let key = key.trim();
        if key.is_empty() {
            return err(&format!("front matter line has no key: `{line}`"));
        }
        if pairs.iter().any(|(k, _)| k == key) {
            return err(&format!("repeated key `{key}`"));
        }
        pairs.push((key.to_string(), unquote(value.trim()).to_string()));
    }
    err("front matter is not closed with `---`")
}

fn unquote(v: &str) -> &str {
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return &v[1..v.len() - 1];
        }
    }
    v
}

pub fn estimate_tokens(text: &str) -> u32 {
    (text.chars().count() as u32).div_ceil(4)
}

pub fn format_tokens(n: u32) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let s = format!("{:.1}", n as f64 / 1000.0);
    format!("{}k", s.strip_suffix(".0").unwrap_or(&s))
}

pub fn version_at_least(running: &str, min: &str) -> bool {
    let parse =
        |v: &str| -> Option<Vec<u64>> { v.trim().split('.').map(|p| p.parse().ok()).collect() };
    let (Some(run), Some(min)) = (parse(running), parse(min)) else {
        return false;
    };
    let len = run.len().max(min.len());
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    for i in 0..len {
        match at(&run, i).cmp(&at(&min, i)) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    true
}
