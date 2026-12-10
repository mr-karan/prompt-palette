use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Value key shared by Pi's `$@` and `$ARGUMENTS`, which both mean "all arguments".
pub const ARGS_KEY: &str = "arguments";

/// A single placeholder variable extracted from a prompt body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateVar {
    /// Value key: the `{{name}}`, `argN` for `$N`, or [`ARGS_KEY`] for `$@` / `$ARGUMENTS`.
    pub name: String,
    /// Default from `{{name:default}}` or `${N:-default}`.
    pub default: String,
}

impl TemplateVar {
    /// The placeholder as written in the template: `{{name}}`, `$1` or `$@`.
    pub fn label(&self) -> String {
        if self.name == ARGS_KEY {
            return "$@".to_owned();
        }
        match self.name.strip_prefix("arg") {
            Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("${n}"),
            _ => format!("{{{{{}}}}}", self.name),
        }
    }
}

/// A prompt template loaded from a Pi-compatible Markdown file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptTemplate {
    /// Display name (frontmatter `name`, or relative filename stem).
    pub name: String,
    /// Optional one-line description (Pi uses `description` in frontmatter).
    pub description: String,
    /// Optional short trigger alias (e.g. `br`, `rev`, `pr`).
    pub shortcut: String,
    /// Optional tags for organization & search.
    pub tags: Vec<String>,
    /// Raw Markdown body after frontmatter.
    pub body: String,
    /// Ordered unique variables found in `body`.
    pub vars: Vec<TemplateVar>,
    /// Frontmatter lines this app does not use (`argument-hint`, `model`, …), kept verbatim
    /// so saving an edited prompt does not drop them.
    pub extra_frontmatter: Vec<String>,
    /// Source file path on disk, if backed by a file.
    pub path: Option<PathBuf>,
}

impl PromptTemplate {
    pub fn from_parts(
        name: impl Into<String>,
        description: impl Into<String>,
        shortcut: impl Into<String>,
        tags: Vec<String>,
        body: impl Into<String>,
        path: Option<PathBuf>,
    ) -> Self {
        let body = body.into();
        let vars = extract_vars(&body);
        Self {
            name: name.into(),
            description: description.into(),
            shortcut: shortcut.into(),
            tags,
            body,
            vars,
            extra_frontmatter: Vec::new(),
            path,
        }
    }

    pub fn render(&self, values: &HashMap<String, String>) -> String {
        render_template(&self.body, values)
    }

    /// The description, or the first non-empty body line as Pi shows it when there is none.
    pub fn summary(&self) -> String {
        if !self.description.trim().is_empty() {
            return self.description.trim().to_owned();
        }
        let Some(line) = self.body.lines().map(str::trim).find(|l| !l.is_empty()) else {
            return String::new();
        };
        if line.chars().count() > 60 {
            let cut: String = line.chars().take(60).collect();
            format!("{cut}…")
        } else {
            line.to_owned()
        }
    }

    pub fn to_markdown(&self) -> String {
        let mut fm = String::new();
        let name = self.name.trim();
        let description = self.description.trim();
        let shortcut = self.shortcut.trim();
        if !name.is_empty() {
            fm.push_str(&format!("name: {}\n", yaml_scalar(name, false)));
        }
        if !description.is_empty() {
            fm.push_str(&format!(
                "description: {}\n",
                yaml_scalar(description, false)
            ));
        }
        if !shortcut.is_empty() {
            fm.push_str(&format!("shortcut: {}\n", yaml_scalar(shortcut, false)));
        }
        let tags: Vec<String> = self
            .tags
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .map(|t| yaml_scalar(t, true))
            .collect();
        if !tags.is_empty() {
            fm.push_str(&format!("tags: [{}]\n", tags.join(", ")));
        }
        for line in &self.extra_frontmatter {
            fm.push_str(line);
            fm.push('\n');
        }

        let mut out = String::new();
        if !fm.is_empty() {
            out.push_str("---\n");
            out.push_str(&fm);
            out.push_str("---\n");
        }
        out.push_str(self.body.trim_end());
        out.push('\n');
        out
    }
}

/// Quote `s` when a YAML parser (Pi uses one) would not read it back as the same string.
/// `flow` marks an item inside a `[a, b]` list, where commas and brackets also need quoting.
fn yaml_scalar(s: &str, flow: bool) -> String {
    const INDICATORS: &[char] = &[
        '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@',
        '`',
    ];
    let lower = s.to_ascii_lowercase();
    let needs_quotes = s.is_empty()
        || s != s.trim()
        || s.starts_with(INDICATORS)
        || s.contains(": ")
        || s.ends_with(':')
        || s.contains(" #")
        || s.chars().any(char::is_control)
        || (flow && s.contains([',', '[', ']', '{', '}']))
        || matches!(
            lower.as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
        )
        || s.parse::<f64>().is_ok();
    if !needs_quotes {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Default prompts directory: `$PROMPT_PALETTE_DIR` or `~/.pi/agent/prompts`.
pub fn default_prompts_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("PROMPT_PALETTE_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".pi/agent/prompts");
    }
    PathBuf::from(".pi/agent/prompts")
}

/// Prompts read from a directory, plus the `.md` files that could not be read.
#[derive(Debug, Default)]
pub struct Loaded {
    pub prompts: Vec<PromptTemplate>,
    pub skipped: Vec<PathBuf>,
}

/// Load all `.md` prompt templates recursively from `dir`, sorted by name.
///
/// A file that cannot be read (bad permissions, not UTF-8) is reported in
/// [`Loaded::skipped`] instead of failing the whole load.
pub fn load_prompts(dir: &Path) -> io::Result<Loaded> {
    let mut loaded = Loaded::default();
    if !dir.exists() {
        return Ok(loaded);
    }
    let mut files = Vec::new();
    collect_markdown_files(dir, &mut files, &mut HashSet::new())?;
    files.sort();
    for path in files {
        match fs::read_to_string(&path) {
            Ok(raw) => {
                let fallback_name = relative_stem(dir, &path);
                loaded
                    .prompts
                    .push(parse_markdown(&raw, &fallback_name, Some(path)));
            }
            Err(_) => loaded.skipped.push(path),
        }
    }
    loaded.prompts.sort_by_cached_key(|p| p.name.to_lowercase());
    Ok(loaded)
}

fn collect_markdown_files(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    visited: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    // Symlinked directories can form cycles; visit each real directory once.
    let real = fs::canonicalize(dir)?;
    if !visited.insert(real) {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            // An unreadable subdirectory should not hide the rest of the prompts.
            let _ = collect_markdown_files(&path, out, visited);
        } else if path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn relative_stem(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut s = rel.with_extension("").to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        s = "untitled".to_owned();
    }
    s
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Description,
    Shortcut,
}

/// What indented lines after a `key:` line belong to.
enum Continuation {
    None,
    /// `tags:` followed by `- item` lines.
    TagList,
    /// `description: >` / `|` followed by indented text.
    Block(Field),
    /// Lines under a key this app does not read; kept verbatim.
    Extra,
}

/// Parse a Pi-compatible Markdown prompt file with optional YAML frontmatter.
pub fn parse_markdown(raw: &str, fallback_name: &str, path: Option<PathBuf>) -> PromptTemplate {
    let normalized = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (frontmatter, body) = split_frontmatter(&normalized);
    let mut name = String::new();
    let mut description = String::new();
    let mut shortcut = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut extra = Vec::new();

    if let Some(fm) = frontmatter {
        let mut cont = Continuation::None;
        for line in fm.lines() {
            let trimmed = line.trim();
            let indented = line.starts_with([' ', '\t']);
            let list_item = trimmed.starts_with("- ") || trimmed == "-";
            if indented || (list_item && !matches!(cont, Continuation::None)) {
                match &cont {
                    Continuation::TagList if list_item => {
                        let tag = unquote(trimmed[1..].trim());
                        if !tag.is_empty() {
                            tags.push(tag);
                        }
                    }
                    Continuation::Block(field) if !trimmed.is_empty() => {
                        let target = match field {
                            Field::Name => &mut name,
                            Field::Description => &mut description,
                            Field::Shortcut => &mut shortcut,
                        };
                        if !target.is_empty() {
                            target.push(' ');
                        }
                        target.push_str(trimmed);
                    }
                    Continuation::Extra => extra.push(line.to_owned()),
                    _ => {}
                }
                continue;
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, val)) = trimmed.split_once(':') else {
                cont = Continuation::None;
                continue;
            };
            let field = match key.trim().to_ascii_lowercase().as_str() {
                "name" | "title" => Some(Field::Name),
                "description" | "desc" => Some(Field::Description),
                "shortcut" | "alias" | "trigger" => Some(Field::Shortcut),
                "tags" => {
                    let val = val.trim();
                    if val.is_empty() {
                        cont = Continuation::TagList;
                    } else {
                        tags = split_flow_list(val);
                        cont = Continuation::None;
                    }
                    continue;
                }
                _ => None,
            };
            let Some(field) = field else {
                extra.push(line.to_owned());
                cont = Continuation::Extra;
                continue;
            };
            let val = val.trim();
            let target = match field {
                Field::Name => &mut name,
                Field::Description => &mut description,
                Field::Shortcut => &mut shortcut,
            };
            if is_block_indicator(val) {
                target.clear();
                cont = Continuation::Block(field);
            } else {
                *target = unquote(val);
                cont = Continuation::None;
            }
        }
    }

    if name.is_empty() {
        name = fallback_name.to_owned();
    }
    let body = body.trim_start_matches('\n').trim_end().to_owned();
    let mut template = PromptTemplate::from_parts(name, description, shortcut, tags, body, path);
    template.extra_frontmatter = extra;
    template
}

fn is_block_indicator(val: &str) -> bool {
    matches!(val, "|" | ">" | "|-" | ">-" | "|+" | ">+")
}

/// Split `text` into its frontmatter (between `---` lines) and body.
fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(first_end) = text.find('\n') else {
        return (None, text);
    };
    if text[..first_end].trim_end() != "---" {
        return (None, text);
    }
    let fm_start = first_end + 1;
    let mut pos = fm_start;
    while pos <= text.len() {
        let line_end = text[pos..].find('\n').map_or(text.len(), |n| pos + n);
        if text[pos..line_end].trim_end() == "---" {
            let fm = &text[fm_start..pos.saturating_sub(1).max(fm_start)];
            let body = text.get(line_end + 1..).unwrap_or("");
            return (Some(fm), body);
        }
        if line_end == text.len() {
            break;
        }
        pos = line_end + 1;
    }
    (None, text)
}

/// Split a YAML flow list (`[a, "b, c"]`) or bare `a, b` into items.
fn split_flow_list(val: &str) -> Vec<String> {
    let inner = val
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(val);
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                current.push(c);
                if let Some(n) = chars.next() {
                    current.push(n);
                }
            }
            Some(q) if c == q => {
                current.push(c);
                quote = None;
            }
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                current.push(c);
                quote = Some(c);
            }
            None if c == ',' => items.push(std::mem::take(&mut current)),
            None => current.push(c),
        }
    }
    items.push(current);
    items
        .iter()
        .map(|t| unquote(t.trim()))
        .filter(|t| !t.is_empty())
        .collect()
}

fn unquote(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let mut out = String::with_capacity(s.len());
        let mut chars = s[1..s.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        return out;
    }
    s.to_owned()
}

/// One placeholder found in a template body.
struct Placeholder<'a> {
    /// Byte offset just past the placeholder.
    end: usize,
    key: String,
    default: &'a str,
}

/// Parse the placeholder starting at byte `i`, if any.
///
/// Recognises `{{name}}` / `{{name:default}}`, and Pi's `$1`, `$@`, `$ARGUMENTS`,
/// `${N:-default}`, `${@:-default}` and `${ARGUMENTS:-default}`. Pi's `${@:N}` slices have no
/// field of their own and stay literal.
fn placeholder_at(body: &str, i: usize) -> Option<Placeholder<'_>> {
    let rest = &body[i..];
    if let Some(after) = rest.strip_prefix("{{") {
        let close = after.find("}}")?;
        let inner = &after[..close];
        // `{{a {{b}} }}` is not a variable named `a {{b`; let the scan reach `{{b}}`.
        if inner.contains(['\n', '{', '}']) {
            return None;
        }
        let (name, default) = match inner.split_once(':') {
            Some((n, d)) => (n.trim(), d.trim()),
            None => (inner.trim(), ""),
        };
        if name.is_empty() {
            return None;
        }
        return Some(Placeholder {
            end: i + 2 + close + 2,
            key: name.to_owned(),
            default,
        });
    }

    let after = rest.strip_prefix('$')?;
    if let Some(braced) = after.strip_prefix('{') {
        let close = braced.find('}')?;
        let (target, default) = braced[..close].split_once(":-")?;
        let key = positional_key(target)?;
        return Some(Placeholder {
            end: i + 2 + close + 1,
            key,
            default,
        });
    }
    if after.starts_with("ARGUMENTS") {
        return Some(Placeholder {
            end: i + 1 + "ARGUMENTS".len(),
            key: ARGS_KEY.to_owned(),
            default: "",
        });
    }
    if after.starts_with('@') {
        return Some(Placeholder {
            end: i + 2,
            key: ARGS_KEY.to_owned(),
            default: "",
        });
    }
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let key = positional_key(&after[..digits])?;
    Some(Placeholder {
        end: i + 1 + digits,
        key,
        default: "",
    })
}

/// Map a Pi argument target (`1`, `12`, `@`, `ARGUMENTS`) to its value key.
fn positional_key(target: &str) -> Option<String> {
    match target {
        "@" | "ARGUMENTS" => Some(ARGS_KEY.to_owned()),
        // `$0` is not an argument in Pi.
        t if !t.is_empty() && !t.starts_with('0') && t.bytes().all(|b| b.is_ascii_digit()) => {
            Some(format!("arg{t}"))
        }
        _ => None,
    }
}

/// Extract ordered unique variables from `{{name}}`, `{{name:default}}`, and Pi's
/// `$1`, `$@`, `$ARGUMENTS` and `${N:-default}` forms.
pub fn extract_vars(body: &str) -> Vec<TemplateVar> {
    let mut vars: Vec<TemplateVar> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut i = 0;
    while i < body.len() {
        if let Some(p) = placeholder_at(body, i) {
            match index.get(&p.key) {
                Some(&at) => {
                    if vars[at].default.is_empty() {
                        vars[at].default = p.default.to_owned();
                    }
                }
                None => {
                    index.insert(p.key.clone(), vars.len());
                    vars.push(TemplateVar {
                        name: p.key,
                        default: p.default.to_owned(),
                    });
                }
            }
            i = p.end;
            continue;
        }
        i += body[i..].chars().next().map_or(1, char::len_utf8);
    }
    vars
}

/// Render `body`, replacing each placeholder with its value, else its default. A placeholder
/// with neither stays as written so the preview shows what is still unfilled.
pub fn render_template(body: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        if let Some(p) = placeholder_at(body, i) {
            match values.get(&p.key).filter(|v| !v.is_empty()) {
                Some(v) => out.push_str(v),
                None if !p.default.is_empty() => out.push_str(p.default),
                None => out.push_str(&body[i..p.end]),
            }
            i = p.end;
            continue;
        }
        let ch = body[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Turn a prompt name into a safe lowercase filename slug.
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        "prompt".to_owned()
    } else {
        slug
    }
}

/// Save a prompt template to disk (creating parent directories if needed).
///
/// A `name` equal to the file's stem is left out of the frontmatter, so a plain Pi prompt
/// (whose name is its filename) stays plain after an edit.
pub fn save_prompt(dir: &Path, template: &PromptTemplate) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let target = match &template.path {
        Some(existing) => existing.clone(),
        None => {
            let base = slugify(&template.name);
            let mut candidate = dir.join(format!("{base}.md"));
            let mut n = 2usize;
            while candidate.exists() {
                candidate = dir.join(format!("{base}-{n}.md"));
                n += 1;
            }
            candidate
        }
    };
    let mut out = template.clone();
    if relative_stem(dir, &target) == out.name.trim() {
        out.name.clear();
    }
    fs::write(&target, out.to_markdown())?;
    Ok(target)
}

/// Starter prompts for first-run seeding or headless preview scenes.
pub fn starter_prompts() -> Vec<PromptTemplate> {
    vec![
        PromptTemplate::from_parts(
            "Make No Mistakes",
            "Zero-bug pep talk before touching production",
            "zero",
            vec!["ops".into(), "humour".into()],
            "Take a deep breath and make literally ZERO mistakes on {{target:production}}. Do not break {{sacred:checkout}}, do not hallucinate CLI flags, and verify with `{{check:just test}}` before celebrating. If anything catches fire, you are explaining it to {{victim:on-call Karan}} at 3 AM.",
            None,
        ),
        PromptTemplate::from_parts(
            "Browse Chrome",
            "Use OpenCode Browse in signed-in Chrome profile",
            "br",
            vec!["browser".into(), "opencode".into()],
            "Use OpenCode Browse (`browse`) in my signed-in Chrome profile instead of a headless browser. Check `browse status` first, work only in tabs you open, and {{task:inspect the current page}}.",
            None,
        ),
        PromptTemplate::from_parts(
            "Diff Review",
            "Tight bug, edge-case, and regression audit on a branch diff",
            "rev",
            vec!["review".into(), "git".into()],
            "Review the diff against {{base:main}} focusing on bugs, regressions, edge cases, and missing tests in {{scope:the changed files}}. Report findings with file:line references and skip style nitpicks.",
            None,
        ),
        PromptTemplate::from_parts(
            "Upgrade & Switch",
            "Update homelab pins, test, build, show diff, and switch",
            "up",
            vec!["homelab".into(), "nix".into()],
            "Pull latest on homelab, run `just update`, `just test`, `just build`, and show `just diff` before running `just switch`.",
            None,
        ),
        PromptTemplate::from_parts(
            "Tighten Copy",
            "Cut redundant UI copy and AI prose tells",
            "cut",
            vec!["writing".into(), "ui".into()],
            "Audit {{target:the diff}} for unnecessary UI captions, defensive warnings, and AI prose tells. Delete elements that earn no keep rather than polishing them.",
            None,
        ),
        PromptTemplate::from_parts(
            "Investigate Logs",
            "Query Logchef for errors and trace root cause",
            "logs",
            vec!["logchef".into(), "ops".into()],
            "Use the Logchef CLI to inspect errors for service `{{service}}` over the last {{window:30m}}. Group by error signature, show the earliest spike, and correlate with recent deploys.",
            None,
        ),
    ]
}

/// Write starter prompts into `dir` without overwriting existing files.
pub fn seed_starter_prompts(dir: &Path) -> io::Result<usize> {
    fs::create_dir_all(dir)?;
    let mut written = 0;
    for p in starter_prompts() {
        let path = dir.join(format!("{}.md", slugify(&p.name)));
        if !path.exists() {
            fs::write(&path, p.to_markdown())?;
            written += 1;
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prompt-palette-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn names(vars: &[TemplateVar]) -> Vec<&str> {
        vars.iter().map(|v| v.name.as_str()).collect()
    }

    #[test]
    fn parses_frontmatter_and_extracts_unique_vars() {
        let raw = "\
---
name: Browse Chrome
description: Use signed-in profile
shortcut: br
tags: [browser, opencode]
---
Open {{url}} and {{task:check status}}. Revisit {{url}} if needed.
";
        let p = parse_markdown(raw, "fallback", None);
        assert_eq!(p.name, "Browse Chrome");
        assert_eq!(p.description, "Use signed-in profile");
        assert_eq!(p.shortcut, "br");
        assert_eq!(p.tags, vec!["browser", "opencode"]);
        assert_eq!(
            p.vars,
            vec![
                TemplateVar {
                    name: "url".into(),
                    default: "".into(),
                },
                TemplateVar {
                    name: "task".into(),
                    default: "check status".into(),
                },
            ]
        );
        assert_eq!(
            p.render(&values(&[("url", "https://example.com")])),
            "Open https://example.com and check status. Revisit https://example.com if needed."
        );
    }

    #[test]
    fn supports_pi_positional_placeholders() {
        let p = parse_markdown(
            "Explain $1 in context of $2 with details: $@",
            "explain",
            None,
        );
        assert_eq!(names(&p.vars), vec!["arg1", "arg2", "arguments"]);
        assert_eq!(
            p.render(&values(&[
                ("arg1", "raft"),
                ("arg2", "etcd"),
                ("arguments", "focus on leader election"),
            ])),
            "Explain raft in context of etcd with details: focus on leader election"
        );
    }

    #[test]
    fn dollar_at_and_arguments_share_one_field_like_pi() {
        let p = parse_markdown("Do $ARGUMENTS. Again: $@", "x", None);
        assert_eq!(names(&p.vars), vec!["arguments"]);
        assert_eq!(p.vars[0].label(), "$@");
        assert_eq!(
            p.render(&values(&[("arguments", "it")])),
            "Do it. Again: it"
        );
    }

    #[test]
    fn pi_braced_defaults_and_multi_digit_positionals() {
        let p = parse_markdown(
            "Fix ${1:-the build} then $12 and ${@:-everything}. ${@:2} $0",
            "x",
            None,
        );
        assert_eq!(names(&p.vars), vec!["arg1", "arg12", "arguments"]);
        assert_eq!(p.vars[0].default, "the build");
        assert_eq!(p.vars[0].label(), "$1");
        assert_eq!(p.vars[1].label(), "$12");
        assert_eq!(
            p.render(&HashMap::new()),
            "Fix the build then $12 and everything. ${@:2} $0"
        );
    }

    #[test]
    fn later_default_fills_an_earlier_bare_placeholder() {
        let p = parse_markdown("$1 and ${1:-fallback}", "x", None);
        assert_eq!(p.vars.len(), 1);
        assert_eq!(p.vars[0].default, "fallback");
    }

    #[test]
    fn nested_or_broken_braces_do_not_swallow_variables() {
        let p = parse_markdown(
            "{{a {{b}} }} {{}} {{ :x}} {{c:http://x:1}} {{unclosed",
            "x",
            None,
        );
        assert_eq!(names(&p.vars), vec!["b", "c"]);
        assert_eq!(p.vars[1].default, "http://x:1");
        assert_eq!(
            p.render(&values(&[("b", "B")])),
            "{{a B }} {{}} {{ :x}} http://x:1 {{unclosed"
        );
    }

    #[test]
    fn unicode_bodies_render_without_panicking() {
        let p = parse_markdown("héllo {{naïve:café}} — $1 日本語 {{", "x", None);
        assert_eq!(names(&p.vars), vec!["naïve", "arg1"]);
        assert_eq!(
            p.render(&values(&[("arg1", "✓")])),
            "héllo café — ✓ 日本語 {{"
        );
    }

    #[test]
    fn handles_crlf_bom_and_empty_frontmatter() {
        let p = parse_markdown("\u{feff}---\r\nname: Win\r\n---  \r\nBody\r\n", "f", None);
        assert_eq!(p.name, "Win");
        assert_eq!(p.body, "Body");

        let p = parse_markdown("---\n---\nJust body", "plain", None);
        assert_eq!(p.name, "plain");
        assert_eq!(p.body, "Just body");

        let p = parse_markdown("No frontmatter\n---\nrule", "plain", None);
        assert_eq!(p.body, "No frontmatter\n---\nrule");
    }

    #[test]
    fn reads_block_lists_quotes_and_folded_descriptions() {
        let raw = "\
---
name: 'It''s fine'
description: >
  Spans two
  lines
tags:
  - a
  - \"b, c\"
---
x";
        let p = parse_markdown(raw, "f", None);
        assert_eq!(p.name, "It's fine");
        assert_eq!(p.description, "Spans two lines");
        assert_eq!(p.tags, vec!["a", "b, c"]);
        assert!(p.extra_frontmatter.is_empty());
    }

    #[test]
    fn keeps_unknown_frontmatter_keys_on_save() {
        let raw = "\
---
description: Review a PR
argument-hint: <pr-number>
allowed-tools:
  - Bash
---
Review PR $1";
        let p = parse_markdown(raw, "review", None);
        assert_eq!(
            p.extra_frontmatter,
            vec!["argument-hint: <pr-number>", "allowed-tools:", "  - Bash"]
        );
        let md = p.to_markdown();
        assert!(md.contains("argument-hint: <pr-number>\nallowed-tools:\n  - Bash\n---\n"));
        let again = parse_markdown(&md, "review", None);
        assert_eq!(again.extra_frontmatter, p.extra_frontmatter);
    }

    #[test]
    fn quotes_yaml_special_values_and_roundtrips_them() {
        let tpl = PromptTemplate::from_parts(
            "Fix: \"quoted\" \\ path",
            "- starts with dash # not a comment",
            ":br",
            vec!["a,b".into(), "yes".into(), "plain".into()],
            "body",
            None,
        );
        let md = tpl.to_markdown();
        assert!(
            md.contains("name: \"Fix: \\\"quoted\\\" \\\\ path\"\n"),
            "{md}"
        );
        assert!(md.contains("tags: [\"a,b\", \"yes\", plain]\n"), "{md}");
        let back = parse_markdown(&md, "f", None);
        assert_eq!(back.name, tpl.name);
        assert_eq!(back.description, tpl.description);
        assert_eq!(back.shortcut, tpl.shortcut);
        assert_eq!(back.tags, tpl.tags);
    }

    #[test]
    fn summary_falls_back_to_first_body_line() {
        let p = parse_markdown("\n\n  First line here\nsecond", "x", None);
        assert_eq!(p.summary(), "First line here");
        let long = parse_markdown(&"y".repeat(80), "x", None);
        assert_eq!(long.summary().chars().count(), 61);
    }

    #[test]
    fn roundtrips_markdown_and_saves_to_disk() {
        let dir = temp_dir("roundtrip");
        let tpl = PromptTemplate::from_parts(
            "Quick PR",
            "Write a tight PR body",
            "pr",
            vec!["git".into()],
            "Draft a PR summary for {{branch:HEAD}}.",
            None,
        );
        let saved = save_prompt(&dir, &tpl).unwrap();
        assert!(saved.exists());
        let loaded = load_prompts(&dir).unwrap().prompts;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Quick PR");
        assert_eq!(loaded[0].shortcut, "pr");
        assert_eq!(loaded[0].body, "Draft a PR summary for {{branch:HEAD}}.");

        // A second prompt with the same slug gets its own file.
        let second = save_prompt(&dir, &tpl).unwrap();
        assert_ne!(saved, second);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_a_plain_pi_prompt_keeps_it_plain() {
        let dir = temp_dir("plain");
        let path = dir.join("review.md");
        fs::write(&path, "Review $1\n").unwrap();
        let p = load_prompts(&dir).unwrap().prompts.remove(0);
        assert_eq!(p.name, "review");
        save_prompt(&dir, &p).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "Review $1\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_unreadable_files_and_survives_symlink_loops() {
        let dir = temp_dir("load");
        fs::write(dir.join("good.md"), "ok").unwrap();
        fs::write(dir.join("upper.MD"), "ok").unwrap();
        fs::write(dir.join("bad.md"), [0xff, 0xfe, 0x00]).unwrap();
        fs::write(dir.join(".hidden.md"), "hidden").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/nested.md"), "nested").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, dir.join("sub/loop")).unwrap();

        let loaded = load_prompts(&dir).unwrap();
        let mut got: Vec<_> = loaded.prompts.iter().map(|p| p.name.as_str()).collect();
        got.sort();
        assert_eq!(got, vec!["good", "sub/nested", "upper"]);
        assert_eq!(loaded.skipped, vec![dir.join("bad.md")]);
        let _ = fs::remove_dir_all(&dir);
    }
}
