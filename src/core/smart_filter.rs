//! Smart filters: pure-Rust regex, `.gitignore` rules, file-type categories, and content
//! substring matching (Feature #15).
//!
//! Zero external crates. Complements `src/core/filter.rs` with advanced matching rules.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// High-level file-type preset categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCategory {
    Images,
    Videos,
    Audio,
    Documents,
    Archives,
    Code,
}

impl FileCategory {
    /// Returns `true` if the extension (without leading dot, case-insensitive) belongs to this category.
    pub fn matches_extension(self, ext: &str) -> bool {
        let e = ext.trim_start_matches('.').to_ascii_lowercase();
        let list: &[&str] = match self {
            FileCategory::Images => &[
                "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "svg", "ico", "heic",
                "raw", "cr2", "nef", "arw",
            ],
            FileCategory::Videos => &[
                "mp4", "mkv", "mov", "avi", "wmv", "webm", "flv", "m4v", "ts", "mts",
            ],
            FileCategory::Audio => &[
                "mp3", "flac", "wav", "aac", "ogg", "m4a", "wma", "opus", "aiff",
            ],
            FileCategory::Documents => &[
                "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "csv",
                "odt", "ods", "odp",
            ],
            FileCategory::Archives => &[
                "zip", "7z", "rar", "tar", "gz", "bz2", "xz", "zst", "iso", "cab",
            ],
            FileCategory::Code => &[
                "rs", "c", "h", "cpp", "hpp", "py", "js", "ts", "tsx", "jsx", "go", "java", "cs",
                "rb", "php", "sh", "ps1", "json", "toml", "yaml", "yml", "xml", "html", "css",
                "sql",
            ],
        };
        list.contains(&e.as_str())
    }
}

/// Compact pure-Rust regular expression matcher supporting `.`, `*`, `+`, `?`, `^`, `$`,
/// character classes `[a-z]`, negated `[^...]`, escapes `\d`/`\w`/`\s`/`\.`, and alternation `|`.
#[derive(Debug, Clone)]
pub struct SimpleRegex {
    branches: Vec<Vec<Atom>>,
    case_insensitive: bool,
}

#[derive(Debug, Clone)]
enum Matcher {
    Any,
    Literal(char),
    Digit,
    Word,
    Space,
    Class { negated: bool, ranges: Vec<(char, char)> },
    Group(Vec<Vec<Atom>>),
    StartAnchor,
    EndAnchor,
}

#[derive(Debug, Clone)]
enum Quantifier {
    One,
    ZeroOrMore,
    OneOrMore,
    ZeroOrOne,
    Repeat(usize, Option<usize>),
}

#[derive(Debug, Clone)]
struct Atom {
    matcher: Matcher,
    quant: Quantifier,
}

impl SimpleRegex {
    /// Compiles a regex pattern. Returns `Err` on malformed character classes or dangling escapes.
    pub fn compile(pattern: &str, case_insensitive: bool) -> Result<Self, String> {
        let mut branches = Vec::new();
        for branch_str in split_top_level_alternation(pattern) {
            branches.push(parse_branch(branch_str, case_insensitive)?);
        }
        Ok(Self {
            branches,
            case_insensitive,
        })
    }

    /// Returns `true` if `text` matches any branch of the regex (unanchored unless `^`/`$` used).
    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = if self.case_insensitive {
            text.chars().flat_map(|c| c.to_lowercase()).collect()
        } else {
            text.chars().collect()
        };
        for branch in &self.branches {
            let anchored_start = matches!(
                branch.first().map(|a| &a.matcher),
                Some(Matcher::StartAnchor)
            );
            if anchored_start {
                if match_atoms(branch, 0, &chars, 0) {
                    return true;
                }
            } else {
                for start in 0..=chars.len() {
                    if match_atoms(branch, 0, &chars, start) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

fn split_top_level_alternation(pattern: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_class = false;
    let mut depth = 0usize;
    let mut escaped = false;
    for (idx, ch) in pattern.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class => depth = depth.saturating_sub(1),
            '|' if !in_class && depth == 0 => {
                out.push(&pattern[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&pattern[start..]);
    out
}

fn parse_branch(branch: &str, case_insensitive: bool) -> Result<Vec<Atom>, String> {
    let chars: Vec<char> = branch.chars().collect();
    let mut atoms = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let matcher = match chars[i] {
            '^' => {
                i += 1;
                Matcher::StartAnchor
            }
            '$' => {
                i += 1;
                Matcher::EndAnchor
            }
            '.' => {
                i += 1;
                Matcher::Any
            }
            '\\' => {
                if i + 1 >= chars.len() {
                    return Err("dangling escape in regex".to_string());
                }
                let next = chars[i + 1];
                i += 2;
                match next {
                    'd' => Matcher::Digit,
                    'w' => Matcher::Word,
                    's' => Matcher::Space,
                    c => Matcher::Literal(fold_char(c, case_insensitive)),
                }
            }
            '(' => {
                i += 1;
                let start = i;
                let mut depth = 1usize;
                let mut in_class = false;
                let mut esc = false;
                while i < chars.len() && depth > 0 {
                    if esc {
                        esc = false;
                    } else {
                        match chars[i] {
                            '\\' => esc = true,
                            '[' if !in_class => in_class = true,
                            ']' if in_class => in_class = false,
                            '(' if !in_class => depth += 1,
                            ')' if !in_class => depth -= 1,
                            _ => {}
                        }
                    }
                    if depth > 0 {
                        i += 1;
                    }
                }
                if depth != 0 {
                    return Err("unclosed group '(' in regex".to_string());
                }
                let inner: String = chars[start..i].iter().collect();
                i += 1; // skip ')'
                let mut group_branches = Vec::new();
                for sub in split_top_level_alternation(&inner) {
                    group_branches.push(parse_branch(sub, case_insensitive)?);
                }
                Matcher::Group(group_branches)
            }
            '[' => {
                i += 1;
                let negated = if i < chars.len() && chars[i] == '^' {
                    i += 1;
                    true
                } else {
                    false
                };
                let mut ranges = Vec::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == ']' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    let lo = fold_char(chars[i], case_insensitive);
                    if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
                        let hi = fold_char(chars[i + 2], case_insensitive);
                        ranges.push((lo.min(hi), lo.max(hi)));
                        i += 3;
                    } else {
                        ranges.push((lo, lo));
                        i += 1;
                    }
                }
                if !closed {
                    return Err("unclosed character class '[' in regex".to_string());
                }
                Matcher::Class { negated, ranges }
            }
            c => {
                i += 1;
                Matcher::Literal(fold_char(c, case_insensitive))
            }
        };

        let quant = if i < chars.len()
            && !matches!(matcher, Matcher::StartAnchor | Matcher::EndAnchor)
        {
            match chars[i] {
                '*' => {
                    i += 1;
                    Quantifier::ZeroOrMore
                }
                '+' => {
                    i += 1;
                    Quantifier::OneOrMore
                }
                '?' => {
                    i += 1;
                    Quantifier::ZeroOrOne
                }
                '{' => {
                    if let Some((q, next_i)) = parse_repeat_quantifier(&chars, i) {
                        i = next_i;
                        q
                    } else {
                        Quantifier::One
                    }
                }
                _ => Quantifier::One,
            }
        } else {
            Quantifier::One
        };

        atoms.push(Atom { matcher, quant });
    }
    Ok(atoms)
}

fn parse_repeat_quantifier(chars: &[char], start: usize) -> Option<(Quantifier, usize)> {
    if start >= chars.len() || chars[start] != '{' {
        return None;
    }
    let mut j = start + 1;
    let min_start = j;
    while j < chars.len() && chars[j].is_ascii_digit() {
        j += 1;
    }
    if j == min_start || j >= chars.len() {
        return None;
    }
    let min_str: String = chars[min_start..j].iter().collect();
    let min = min_str.parse::<usize>().ok()?;
    if chars[j] == '}' {
        return Some((Quantifier::Repeat(min, Some(min)), j + 1));
    }
    if chars[j] != ',' {
        return None;
    }
    j += 1;
    if j < chars.len() && chars[j] == '}' {
        return Some((Quantifier::Repeat(min, None), j + 1));
    }
    let max_start = j;
    while j < chars.len() && chars[j].is_ascii_digit() {
        j += 1;
    }
    if j == max_start || j >= chars.len() || chars[j] != '}' {
        return None;
    }
    let max_str: String = chars[max_start..j].iter().collect();
    let max = max_str.parse::<usize>().ok()?;
    if max < min {
        return None;
    }
    Some((Quantifier::Repeat(min, Some(max)), j + 1))
}

fn fold_char(c: char, case_insensitive: bool) -> char {
    if case_insensitive {
        c.to_lowercase().next().unwrap_or(c)
    } else {
        c
    }
}

fn char_matches(m: &Matcher, ch: char) -> bool {
    match m {
        Matcher::Any => ch != '\n',
        Matcher::Literal(c) => *c == ch,
        Matcher::Digit => ch.is_ascii_digit(),
        Matcher::Word => ch.is_ascii_alphanumeric() || ch == '_',
        Matcher::Space => ch.is_whitespace(),
        Matcher::Class { negated, ranges } => {
            let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
            if *negated { !hit } else { hit }
        }
        Matcher::Group(_) | Matcher::StartAnchor | Matcher::EndAnchor => false,
    }
}

fn match_group_once(branches: &[Vec<Atom>], text: &[char], ti: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    for branch in branches {
        collect_branch_ends(branch, 0, text, ti, &mut ends);
    }
    ends
}

fn collect_branch_ends(
    atoms: &[Atom],
    ai: usize,
    text: &[char],
    ti: usize,
    out: &mut Vec<usize>,
) {
    if ai == atoms.len() {
        if !out.contains(&ti) {
            out.push(ti);
        }
        return;
    }
    let atom = &atoms[ai];
    match &atom.matcher {
        Matcher::StartAnchor => {
            if ti == 0 {
                collect_branch_ends(atoms, ai + 1, text, ti, out);
            }
        }
        Matcher::EndAnchor => {
            if ti == text.len() {
                collect_branch_ends(atoms, ai + 1, text, ti, out);
            }
        }
        Matcher::Group(sub) => {
            let ends = match_group_once(sub, text, ti);
            for end in ends {
                collect_branch_ends(atoms, ai + 1, text, end, out);
            }
        }
        _ => match atom.quant {
            Quantifier::One => {
                if ti < text.len() && char_matches(&atom.matcher, text[ti]) {
                    collect_branch_ends(atoms, ai + 1, text, ti + 1, out);
                }
            }
            Quantifier::ZeroOrOne => {
                if ti < text.len() && char_matches(&atom.matcher, text[ti]) {
                    collect_branch_ends(atoms, ai + 1, text, ti + 1, out);
                }
                collect_branch_ends(atoms, ai + 1, text, ti, out);
            }
            Quantifier::ZeroOrMore => {
                let mut max_end = ti;
                while max_end < text.len() && char_matches(&atom.matcher, text[max_end]) {
                    max_end += 1;
                }
                for end in (ti..=max_end).rev() {
                    collect_branch_ends(atoms, ai + 1, text, end, out);
                }
            }
            Quantifier::OneOrMore => {
                let mut max_end = ti;
                while max_end < text.len() && char_matches(&atom.matcher, text[max_end]) {
                    max_end += 1;
                }
                for end in (ti + 1..=max_end).rev() {
                    collect_branch_ends(atoms, ai + 1, text, end, out);
                }
            }
            Quantifier::Repeat(min, max) => {
                let cap = max.map(|m| ti.saturating_add(m).min(text.len())).unwrap_or(text.len());
                let mut max_end = ti;
                while max_end < cap && char_matches(&atom.matcher, text[max_end]) {
                    max_end += 1;
                }
                let min_end = ti.saturating_add(min);
                if max_end >= min_end {
                    for end in (min_end..=max_end).rev() {
                        collect_branch_ends(atoms, ai + 1, text, end, out);
                    }
                }
            }
        },
    }
}

fn match_atoms(atoms: &[Atom], ai: usize, text: &[char], ti: usize) -> bool {
    if ai == atoms.len() {
        return true;
    }
    let atom = &atoms[ai];
    match &atom.matcher {
        Matcher::StartAnchor => {
            return ti == 0 && match_atoms(atoms, ai + 1, text, ti);
        }
        Matcher::EndAnchor => {
            return ti == text.len() && match_atoms(atoms, ai + 1, text, ti);
        }
        Matcher::Group(sub) => {
            let ends = match_group_once(sub, text, ti);
            match atom.quant {
                Quantifier::One => {
                    return ends
                        .into_iter()
                        .any(|end| match_atoms(atoms, ai + 1, text, end));
                }
                Quantifier::ZeroOrOne => {
                    return ends
                        .into_iter()
                        .any(|end| match_atoms(atoms, ai + 1, text, end))
                        || match_atoms(atoms, ai + 1, text, ti);
                }
                Quantifier::ZeroOrMore | Quantifier::OneOrMore => {
                    if matches!(atom.quant, Quantifier::ZeroOrMore)
                        && match_atoms(atoms, ai + 1, text, ti)
                    {
                        return true;
                    }
                    return ends.into_iter().any(|end| {
                        end > ti
                            && (match_atoms(atoms, ai + 1, text, end)
                                || match_atoms(atoms, ai, text, end))
                    });
                }
                Quantifier::Repeat(min, max) => {
                    let mut frontier = vec![ti];
                    let limit = max.unwrap_or(text.len().saturating_sub(ti) + 1);
                    for count in 0..=limit {
                        if count >= min
                            && frontier
                                .iter()
                                .any(|&pos| match_atoms(atoms, ai + 1, text, pos))
                        {
                            return true;
                        }
                        if count == limit {
                            break;
                        }
                        let mut next = Vec::new();
                        for &pos in &frontier {
                            for end in match_group_once(sub, text, pos) {
                                if end > pos && !next.contains(&end) {
                                    next.push(end);
                                }
                            }
                        }
                        if next.is_empty() {
                            break;
                        }
                        frontier = next;
                    }
                    return false;
                }
            }
        }
        _ => {}
    }

    match atom.quant {
        Quantifier::One => {
            ti < text.len()
                && char_matches(&atom.matcher, text[ti])
                && match_atoms(atoms, ai + 1, text, ti + 1)
        }
        Quantifier::ZeroOrOne => {
            (ti < text.len()
                && char_matches(&atom.matcher, text[ti])
                && match_atoms(atoms, ai + 1, text, ti + 1))
                || match_atoms(atoms, ai + 1, text, ti)
        }
        Quantifier::ZeroOrMore => {
            let mut max_end = ti;
            while max_end < text.len() && char_matches(&atom.matcher, text[max_end]) {
                max_end += 1;
            }
            for end in (ti..=max_end).rev() {
                if match_atoms(atoms, ai + 1, text, end) {
                    return true;
                }
            }
            false
        }
        Quantifier::OneOrMore => {
            let mut max_end = ti;
            while max_end < text.len() && char_matches(&atom.matcher, text[max_end]) {
                max_end += 1;
            }
            if max_end == ti {
                return false;
            }
            for end in (ti + 1..=max_end).rev() {
                if match_atoms(atoms, ai + 1, text, end) {
                    return true;
                }
            }
            false
        }
        Quantifier::Repeat(min, max) => {
            let cap = max.map(|m| ti.saturating_add(m).min(text.len())).unwrap_or(text.len());
            let mut max_end = ti;
            while max_end < cap && char_matches(&atom.matcher, text[max_end]) {
                max_end += 1;
            }
            let min_end = ti.saturating_add(min);
            if max_end < min_end {
                return false;
            }
            for end in (min_end..=max_end).rev() {
                if match_atoms(atoms, ai + 1, text, end) {
                    return true;
                }
            }
            false
        }
    }
}

/// `.gitignore`-compatible rule matcher (comments, negation `!`, directory-only `/`,
/// leading-slash anchoring, and `**` globstar).
#[derive(Debug, Clone, Default)]
pub struct GitIgnoreMatcher {
    rules: Vec<GitIgnoreRule>,
}

#[derive(Debug, Clone)]
struct GitIgnoreRule {
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

impl GitIgnoreMatcher {
    /// Parses `.gitignore` file contents.
    pub fn parse(content: &str) -> Self {
        let mut rules = Vec::new();
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (negated, rest) = match line.strip_prefix('!') {
                Some(r) => (true, r),
                None => (false, line),
            };
            let (dir_only, rest) = match rest.strip_suffix('/') {
                Some(r) => (true, r),
                None => (false, rest),
            };
            let (anchored, pat) = match rest.strip_prefix('/') {
                Some(r) => (true, r),
                None => (rest.contains('/'), rest),
            };
            if !pat.is_empty() {
                rules.push(GitIgnoreRule {
                    pattern: pat.to_string(),
                    negated,
                    dir_only,
                    anchored,
                });
            }
        }
        Self { rules }
    }

    /// Returns `true` if `relative_path` (slash-separated) should be ignored.
    pub fn is_ignored(&self, relative_path: &str, is_dir: bool) -> bool {
        let norm = relative_path.replace('\\', "/");
        let norm = norm.trim_start_matches('/');
        let file_name = norm.rsplit('/').next().unwrap_or(norm);

        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            let matched = if rule.anchored {
                glob_match(&rule.pattern, norm)
            } else {
                glob_match(&rule.pattern, file_name) || glob_match(&rule.pattern, norm)
            };
            if matched {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_rec(&p, 0, &t, 0)
}

fn glob_match_rec(p: &[char], pi: usize, t: &[char], ti: usize) -> bool {
    if pi == p.len() {
        return ti == t.len();
    }
    if p[pi] == '*' {
        if pi + 1 < p.len() && p[pi + 1] == '*' {
            // `**` matches across `/` boundaries.
            let mut next_pi = pi + 2;
            if next_pi < p.len() && p[next_pi] == '/' {
                next_pi += 1;
            }
            for k in ti..=t.len() {
                if glob_match_rec(p, next_pi, t, k) {
                    return true;
                }
            }
            return false;
        }
        // Single `*` matches anything except `/`.
        for k in ti..=t.len() {
            if glob_match_rec(p, pi + 1, t, k) {
                return true;
            }
            if k < t.len() && t[k] == '/' {
                break;
            }
        }
        return false;
    }
    if ti < t.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
        return glob_match_rec(p, pi + 1, t, ti + 1);
    }
    false
}

/// Composite smart filter combining regex, `.gitignore`, file categories, and content substring.
#[derive(Debug, Clone, Default)]
pub struct SmartFilter {
    pub include_regex: Option<SimpleRegex>,
    pub exclude_regex: Option<SimpleRegex>,
    pub gitignore: Option<GitIgnoreMatcher>,
    pub categories: Vec<FileCategory>,
    /// If set, only match files whose first `content_scan_bytes` contain this byte sequence.
    pub content_contains: Option<Vec<u8>>,
    pub content_scan_bytes: usize,
}

impl SmartFilter {
    /// Evaluates whether a file at `full_path` (with `relative_path`) passes all active criteria.
    pub fn matches_file(&self, full_path: &Path, relative_path: &str, is_dir: bool) -> bool {
        if let Some(gi) = &self.gitignore {
            if gi.is_ignored(relative_path, is_dir) {
                return false;
            }
        }
        if is_dir {
            return true;
        }
        if let Some(inc) = &self.include_regex {
            if !inc.is_match(relative_path) {
                return false;
            }
        }
        if let Some(exc) = &self.exclude_regex {
            if exc.is_match(relative_path) {
                return false;
            }
        }
        if !self.categories.is_empty() {
            let ext = full_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if !self.categories.iter().any(|c| c.matches_extension(ext)) {
                return false;
            }
        }
        if let Some(needle) = &self.content_contains {
            if !needle.is_empty() {
                let cap = self.content_scan_bytes.max(64 * 1024);
                let Ok(mut f) = File::open(full_path) else {
                    return false;
                };
                let mut buf = vec![0u8; cap];
                let n = f.read(&mut buf).unwrap_or(0);
                if !buf[..n].windows(needle.len()).any(|w| w == needle.as_slice()) {
                    return false;
                }
            }
        }
        true
    }
}
