//! Raycast-style prompt template palette built with Rune.
//!
//! Reads Pi-compatible Markdown files from `~/.pi/agent/prompts/*.md` (override with
//! `PROMPT_PALETTE_DIR`), fuzzy-searches by shortcut/name/tags/body, fills any `{{var}}`
//! or `$1`/`$@` placeholders, copies the expanded prompt to the OS clipboard (using
//! persistent `wl-copy` / `pbcopy` so the clipboard survives window close), and exits.

#![forbid(unsafe_code)]

mod clipboard;
mod fuzzy;
mod prompts;
mod single_instance;

use std::collections::HashMap;
use std::path::PathBuf;

use rune::tok::{self, Theme, radius, type_};
use rune::{
    App, AppSpec, Color, Cursor, Cx, El, Key, KeyEvent, ResizeEdge, ScrollSpec, TextEdit,
    TextStyle, Tx, WindowOptions, WindowSpec, col, el, row, spacer, text, text_input,
};

use crate::fuzzy::filter_prompts;
use crate::prompts::{
    PromptTemplate, default_prompts_dir, load_prompts, save_prompt, seed_starter_prompts,
    starter_prompts,
};

const fn font_size(base: TextStyle, size: f32) -> TextStyle {
    TextStyle { size, ..base }
}

const fn font_size_lh(base: TextStyle, size: f32, lh: f32) -> TextStyle {
    TextStyle {
        size,
        line_height: lh,
        ..base
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Search,
    Fill,
    Editor,
}

const USAGE: &str = "\
Usage: prompt-palette [--dir <path>] [--stay] [--print]

Search Markdown prompt templates, fill their placeholders and copy the result.

Options:
  --dir <path>   Read prompts from <path> (default: $PROMPT_PALETTE_DIR or ~/.pi/agent/prompts)
  --stay         Keep the window open after copying
  --print        Also print the expanded prompt to stdout
  -h, --help     Show this help
  -V, --version  Show the version

Rune's headless flags (--scene, --snap, --video, --script, …) are also accepted;
`--list-scenes` prints the scenes.
";

/// Label for the primary modifier in key hints.
const MOD: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl+"
};

/// Flags parsed in `main`, read by the state initializer (which must be a plain `fn`).
static CLI: std::sync::OnceLock<CliConfig> = std::sync::OnceLock::new();

#[derive(Clone, Debug, Default)]
struct CliConfig {
    prompts_dir: Option<PathBuf>,
    stay_open: bool,
    print_stdout: bool,
    force_light: bool,
}

impl CliConfig {
    fn from_args() -> Self {
        let mut cfg = Self::default();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--dir" => {
                    if let Some(p) = args.next() {
                        cfg.prompts_dir = Some(PathBuf::from(p));
                    }
                }
                "--stay" => cfg.stay_open = true,
                "--print" => cfg.print_stdout = true,
                "-h" | "--help" => {
                    print!("{USAGE}");
                    std::process::exit(0);
                }
                "-V" | "--version" => {
                    println!("prompt-palette {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                // Rune's own flags (--scene, --snap, --video, …) pass through.
                _ => {}
            }
        }
        cfg
    }
}

struct State {
    prompts_dir: PathBuf,
    prompts: Vec<PromptTemplate>,
    mode: Mode,
    query: TextEdit,
    picked: usize,
    // Fill mode state
    fill_prompt_idx: usize,
    fill_fields: Vec<TextEdit>,
    fill_focus: usize,
    // Editor mode state
    edit_existing_path: Option<PathBuf>,
    edit_extra_frontmatter: Vec<String>,
    edit_name: TextEdit,
    edit_shortcut: TextEdit,
    edit_description: TextEdit,
    edit_tags: TextEdit,
    edit_body: TextEdit,
    // Behaviour & feedback
    stay_open: bool,
    print_stdout: bool,
    force_light: bool,
    status: Option<String>,
    last_copied: Option<String>,
    /// Skip invoking OS clipboard subprocesses in unit tests / headless scenes.
    headless_copy: bool,
}

impl State {
    fn new(cfg: CliConfig) -> Self {
        let dir = cfg.prompts_dir.unwrap_or_else(default_prompts_dir);
        let (prompts, status) = match load_prompts(&dir) {
            Ok(loaded) => (loaded.prompts, skipped_note(&loaded.skipped)),
            Err(err) => (
                Vec::new(),
                Some(format!("Could not read {}: {err}", compact_path(&dir))),
            ),
        };
        let mut query = TextEdit::new("");
        query.focused = true;
        Self {
            prompts_dir: dir,
            prompts,
            mode: Mode::Search,
            query,
            picked: 0,
            fill_prompt_idx: 0,
            fill_fields: Vec::new(),
            fill_focus: 0,
            edit_existing_path: None,
            edit_extra_frontmatter: Vec::new(),
            edit_name: TextEdit::new(""),
            edit_shortcut: TextEdit::new(""),
            edit_description: TextEdit::new(""),
            edit_tags: TextEdit::new(""),
            edit_body: TextEdit::new(""),
            stay_open: cfg.stay_open,
            print_stdout: cfg.print_stdout,
            force_light: cfg.force_light,
            status,
            last_copied: None,
            headless_copy: false,
        }
    }

    fn with_demo_prompts(mut self) -> Self {
        self.prompts = starter_prompts();
        self.headless_copy = true;
        self
    }

    fn filtered(&self) -> Vec<usize> {
        filter_prompts(&self.prompts, &self.query.text)
    }

    fn selected_prompt_index(&self) -> Option<usize> {
        let hits = self.filtered();
        if hits.is_empty() {
            None
        } else {
            hits.get(self.picked.min(hits.len() - 1)).copied()
        }
    }

    fn reload(&mut self) {
        match load_prompts(&self.prompts_dir) {
            Ok(loaded) => {
                self.prompts = loaded.prompts;
                self.picked = 0;
                self.status = Some(match skipped_note(&loaded.skipped) {
                    Some(note) => format!("Loaded {} prompts · {note}", self.prompts.len()),
                    None => format!("Loaded {} prompts", self.prompts.len()),
                });
            }
            Err(err) => {
                self.status = Some(format!("Reload failed: {err}"));
            }
        }
    }

    fn seed_starters(&mut self) {
        match seed_starter_prompts(&self.prompts_dir) {
            Ok(n) => {
                self.reload();
                self.status = Some(format!(
                    "Created {n} starter prompts in {}",
                    compact_path(&self.prompts_dir)
                ));
            }
            Err(err) => {
                self.status = Some(format!("Could not create starters: {err}"));
            }
        }
    }

    /// Copy the selected prompt immediately (expanding any variable defaults).
    fn copy_selected(&mut self, tx: &mut Tx) {
        let Some(idx) = self.selected_prompt_index() else {
            return;
        };
        let name = self.prompts[idx].name.clone();
        let expanded = self.prompts[idx].render(&HashMap::new());
        self.finish_copy(&name, &expanded, tx);
    }

    /// Open the Fill Variables view for the selected prompt (or copy directly if it has none).
    fn fill_selected(&mut self, tx: &mut Tx) {
        let Some(idx) = self.selected_prompt_index() else {
            return;
        };
        if self.prompts[idx].vars.is_empty() {
            self.copy_selected(tx);
        } else {
            self.enter_fill(idx);
        }
    }

    fn handle_escape(&mut self, tx: &mut Tx) {
        match self.mode {
            Mode::Search => tx.quit(),
            Mode::Fill | Mode::Editor => self.back_to_search(),
        }
    }

    fn enter_fill(&mut self, idx: usize) {
        self.fill_prompt_idx = idx;
        self.fill_fields = self.prompts[idx]
            .vars
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let mut ed = TextEdit::new("");
                ed.focused = i == 0;
                ed
            })
            .collect();
        self.fill_focus = 0;
        self.query.focused = false;
        self.mode = Mode::Fill;
        self.status = None;
    }

    fn set_fill_focus(&mut self, next: usize) {
        if self.fill_fields.is_empty() {
            return;
        }
        let target = next % self.fill_fields.len();
        self.fill_focus = target;
        for (i, field) in self.fill_fields.iter_mut().enumerate() {
            field.focused = i == target;
        }
    }

    fn rendered_fill_text(&self) -> String {
        let Some(prompt) = self.prompts.get(self.fill_prompt_idx) else {
            return String::new();
        };
        let mut values = HashMap::new();
        for (var, field) in prompt.vars.iter().zip(self.fill_fields.iter()) {
            values.insert(var.name.clone(), field.text.clone());
        }
        prompt.render(&values)
    }

    fn commit_fill(&mut self, tx: &mut Tx) {
        let Some(prompt) = self.prompts.get(self.fill_prompt_idx) else {
            return;
        };
        let name = prompt.name.clone();
        let expanded = self.rendered_fill_text();
        self.finish_copy(&name, &expanded, tx);
    }

    fn finish_copy(&mut self, name: &str, expanded: &str, tx: &mut Tx) {
        self.last_copied = Some(expanded.to_owned());
        if self.print_stdout {
            println!("{expanded}");
        }
        if self.headless_copy {
            self.status = Some(format!("✓ Copied \"{name}\" to clipboard"));
            if !self.stay_open {
                tx.quit();
            }
            return;
        }
        match clipboard::copy_persistent(expanded) {
            Ok(via) => {
                self.status = Some(format!("✓ Copied \"{name}\" via {via}"));
                if !self.stay_open {
                    tx.quit();
                }
            }
            Err(err) => {
                self.status = Some(format!("Clipboard error: {err}"));
            }
        }
    }

    fn enter_new_editor(&mut self) {
        self.edit_existing_path = None;
        self.edit_extra_frontmatter.clear();
        self.edit_name = TextEdit::new("");
        self.edit_name.focused = true;
        self.edit_shortcut = TextEdit::new("");
        self.edit_description = TextEdit::new("");
        self.edit_tags = TextEdit::new("");
        self.edit_body = TextEdit::new("");
        self.query.focused = false;
        self.mode = Mode::Editor;
        self.status = None;
    }

    fn enter_edit_selected(&mut self) {
        let Some(idx) = self.selected_prompt_index() else {
            return;
        };
        let p = self.prompts[idx].clone();
        self.edit_existing_path = p.path;
        self.edit_extra_frontmatter = p.extra_frontmatter;
        self.edit_name = TextEdit::new(&p.name);
        self.edit_name.focused = true;
        self.edit_shortcut = TextEdit::new(&p.shortcut);
        self.edit_description = TextEdit::new(&p.description);
        self.edit_tags = TextEdit::new(p.tags.join(", "));
        self.edit_body = TextEdit::new(&p.body);
        self.query.focused = false;
        self.mode = Mode::Editor;
        self.status = None;
    }

    fn save_editor(&mut self) {
        let name = self.edit_name.text.trim().to_owned();
        let body = self.edit_body.text.trim().to_owned();
        if name.is_empty() {
            self.status = Some("Name is required".to_owned());
            return;
        }
        if body.is_empty() {
            self.status = Some("Prompt body is required".to_owned());
            return;
        }
        let tags: Vec<String> = self
            .edit_tags
            .text
            .split(',')
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        // Shortcuts are typed as `:br` or `/br` when searching; store the bare alias.
        let shortcut = self.edit_shortcut.text.trim();
        let shortcut = shortcut.trim_start_matches([':', '/']).trim().to_owned();
        let mut tpl = PromptTemplate::from_parts(
            name.clone(),
            self.edit_description.text.trim().to_owned(),
            shortcut,
            tags,
            body,
            self.edit_existing_path.clone(),
        );
        tpl.extra_frontmatter = self.edit_extra_frontmatter.clone();
        match save_prompt(&self.prompts_dir, &tpl) {
            Ok(saved_path) => {
                self.reload();
                if let Some(pos) = self
                    .prompts
                    .iter()
                    .position(|p| p.path.as_ref() == Some(&saved_path))
                {
                    self.query.clear();
                    self.picked = pos;
                }
                self.back_to_search();
                self.status = Some(format!("✓ Saved \"{name}\""));
            }
            Err(err) => {
                self.status = Some(format!("Save failed: {err}"));
            }
        }
    }

    fn back_to_search(&mut self) {
        self.mode = Mode::Search;
        self.query.focused = true;
        for f in &mut self.fill_fields {
            f.focused = false;
        }
        for f in [
            &mut self.edit_name,
            &mut self.edit_shortcut,
            &mut self.edit_description,
            &mut self.edit_tags,
            &mut self.edit_body,
        ] {
            f.focused = false;
        }
    }

    /// Move the selection by `delta` rows (wrapping) and keep the row on screen.
    fn move_selection(&mut self, delta: isize, tx: &mut Tx) {
        let hits = self.filtered();
        if hits.is_empty() {
            return;
        }
        let n = hits.len() as isize;
        let current = self.picked.min(hits.len() - 1) as isize;
        self.picked = (current + delta).rem_euclid(n) as usize;
        tx.scroll_into_view_in("list-pane", format!("prompt-row-{}", hits[self.picked]));
    }
}

fn skipped_note(skipped: &[PathBuf]) -> Option<String> {
    match skipped {
        [] => None,
        [one] => Some(format!("skipped unreadable {}", compact_path(one))),
        many => Some(format!("skipped {} unreadable files", many.len())),
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn compact_path(p: &std::path::Path) -> String {
    if let Ok(home) = std::env::var("HOME") {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(&home) {
            return format!("~{rest}");
        }
    }
    p.display().to_string()
}

fn is_primary_mod(ev: &KeyEvent) -> bool {
    ev.mods.cmd || ev.mods.ctrl
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = if s.force_light {
        false
    } else {
        cx.system_dark()
    };
    let t = tok::theme(dark);
    let accent = tok::accent(0, dark);

    let inner = match s.mode {
        Mode::Search => search_view(s, t, accent, dark),
        Mode::Fill => fill_view(s, t, accent, dark),
        Mode::Editor => editor_view(s, t, accent, dark),
    };

    let border_col = if dark {
        Color::WHITE.alpha(0.12)
    } else {
        Color::BLACK.alpha(0.12)
    };

    let panel = col()
        .key("panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .fill(t.card)
        .border(1.0, border_col)
        .child(inner);

    const EDGE: f32 = 6.0;
    const CORNER: f32 = 12.0;

    col()
        .w_full()
        .h_full()
        .on_escape(|s: &mut State, tx: &mut Tx| s.handle_escape(tx))
        .child(panel)
        .child(
            el().key("resize-n")
                .pin(Some(CORNER), Some(0.0), Some(CORNER), None)
                .h(EDGE)
                .window_resize(ResizeEdge::North),
        )
        .child(
            el().key("resize-s")
                .pin(Some(CORNER), None, Some(CORNER), Some(0.0))
                .h(EDGE)
                .window_resize(ResizeEdge::South),
        )
        .child(
            el().key("resize-w")
                .pin(Some(0.0), Some(CORNER), None, Some(CORNER))
                .w(EDGE)
                .window_resize(ResizeEdge::West),
        )
        .child(
            el().key("resize-e")
                .pin(None, Some(CORNER), Some(0.0), Some(CORNER))
                .w(EDGE)
                .window_resize(ResizeEdge::East),
        )
        .child(
            el().key("resize-se")
                .pin(None, None, Some(0.0), Some(0.0))
                .size(CORNER, CORNER)
                .window_resize(ResizeEdge::SouthEast),
        )
}

fn pill(label: impl Into<String>, bg: Color, fg: Color) -> El {
    row().h(20.0).px(7.0).radius(5.0).center_y().fill(bg).child(
        text(label.into())
            .font(font_size(type_::LABEL, 11.0))
            .color(fg),
    )
}

fn kbd_hint(keys: &str, desc: &str, t: Theme, dark: bool) -> El {
    let chip_bg = if dark {
        Color::WHITE.alpha(0.08)
    } else {
        Color::BLACK.alpha(0.06)
    };
    row()
        .gap(5.0)
        .center_y()
        .child(
            row()
                .h(19.0)
                .px(5.0)
                .radius(4.0)
                .center_y()
                .fill(chip_bg)
                .child(
                    text(keys)
                        .font(font_size(type_::LABEL, 10.5))
                        .color(t.text_secondary),
                ),
        )
        .child(
            text(desc)
                .font(font_size(type_::LABEL, 11.0))
                .color(t.text_secondary.alpha(0.85)),
        )
}

fn action_button(
    key: &'static str,
    label: &str,
    primary: bool,
    t: Theme,
    accent: Color,
    dark: bool,
) -> El {
    let bg = if primary {
        accent
    } else if dark {
        Color::WHITE.alpha(0.08)
    } else {
        Color::BLACK.alpha(0.06)
    };
    let fg = if primary { Color::WHITE } else { t.text };
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(28.0)
        .px(11.0)
        .radius(radius::SM)
        .center_y()
        .fill(bg)
        .child(text(label).font(type_::LABEL).color(fg))
}

fn search_view(s: &State, t: Theme, accent: Color, dark: bool) -> El {
    let hits = s.filtered();
    let active_row = if hits.is_empty() {
        0
    } else {
        s.picked.min(hits.len() - 1)
    };
    let selected_prompt = hits.get(active_row).map(|&i| &s.prompts[i]);

    let search_input = text_input(&s.query, font_size_lh(type_::BODY, 15.0, 24.0))
        .key("query")
        .label("Search prompts")
        .single_line()
        .autofocus()
        .grow(1.0)
        .color(t.text)
        .placeholder(
            "Search prompts or type :shortcut…",
            t.text_secondary.alpha(0.75),
        )
        .on_edit(|s: &mut State| &mut s.query)
        .on_input_change(|s: &mut State, _| s.picked = 0)
        .on_input_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if is_primary_mod(ev)
                && let Key::Text(ref ch) = ev.key
            {
                match ch.to_ascii_lowercase().as_str() {
                    "n" => {
                        s.enter_new_editor();
                        return true;
                    }
                    "e" => {
                        s.enter_edit_selected();
                        return true;
                    }
                    "r" => {
                        s.reload();
                        return true;
                    }
                    _ => {}
                }
            }
            match ev.key {
                Key::Down => {
                    s.move_selection(1, tx);
                    true
                }
                Key::Up => {
                    s.move_selection(-1, tx);
                    true
                }
                Key::Tab => {
                    if let Some(idx) = s.selected_prompt_index()
                        && !s.prompts[idx].vars.is_empty()
                    {
                        s.enter_fill(idx);
                        return true;
                    }
                    false
                }
                Key::Escape => {
                    s.handle_escape(tx);
                    true
                }
                _ => false,
            }
        })
        .on_submit(|s: &mut State, tx: &mut Tx| s.copy_selected(tx));

    let count_badge = pill(
        format!("{}/{}", hits.len(), s.prompts.len()),
        if dark {
            Color::WHITE.alpha(0.07)
        } else {
            Color::BLACK.alpha(0.06)
        },
        t.text_secondary,
    );

    let new_btn = action_button("new-prompt-btn", "+ New", false, t, accent, dark)
        .on_press(|s: &mut State| s.enter_new_editor());

    let header = row()
        .key("search-header")
        .h(54.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .window_drag()
        .child(text("⌘").font(font_size(type_::TITLE, 15.0)).color(accent))
        .child(search_input)
        .child(count_badge)
        .child(new_btn);

    let body = if s.prompts.is_empty() {
        let seed_btn = action_button(
            "seed-starters-btn",
            "Create starter prompts",
            true,
            t,
            accent,
            dark,
        )
        .on_press(|s: &mut State| s.seed_starters());
        let create_btn = action_button("empty-new-btn", "New blank prompt", false, t, accent, dark)
            .on_press(|s: &mut State| s.enter_new_editor());
        col()
            .key("empty-state")
            .w_full()
            .grow(1.0)
            .center()
            .gap(10.0)
            .padding(24.0)
            .child(
                text("No prompt templates found")
                    .font(type_::TITLE)
                    .color(t.text),
            )
            .child(
                text(format!(
                    "Drop Pi-compatible .md files in {}",
                    compact_path(&s.prompts_dir)
                ))
                .font(type_::BODY)
                .color(t.text_secondary),
            )
            .child(row().gap(10.0).child(seed_btn).child(create_btn))
    } else {
        // Left list
        let mut list = col().key("prompt-list").w_full().padding(8.0).gap(3.0);
        if hits.is_empty() {
            list = list.child(
                col().w_full().padding(16.0).center().child(
                    text("No matching prompts")
                        .font(type_::BODY)
                        .color(t.text_secondary),
                ),
            );
        } else {
            for (row_idx, &p_idx) in hits.iter().enumerate() {
                let p = &s.prompts[p_idx];
                let is_on = row_idx == active_row;
                let row_bg = if is_on {
                    accent.alpha(if dark { 0.88 } else { 0.92 })
                } else {
                    Color::TRANSPARENT
                };
                let title_col = if is_on { Color::WHITE } else { t.text };
                let sub_col = if is_on {
                    Color::WHITE.alpha(0.82)
                } else {
                    t.text_secondary
                };
                let badge_bg = if is_on {
                    Color::WHITE.alpha(0.20)
                } else if dark {
                    Color::WHITE.alpha(0.08)
                } else {
                    Color::BLACK.alpha(0.07)
                };
                let badge_fg = if is_on {
                    Color::WHITE
                } else {
                    t.text_secondary
                };

                let mut top_line = row().w_full().gap(6.0).center_y().child(
                    text(&p.name)
                        .font(font_size(type_::BODY, 13.5))
                        .color(title_col)
                        .truncate(),
                );
                top_line = top_line.child(spacer());
                if !p.shortcut.is_empty() {
                    top_line = top_line.child(pill(format!(":{}", p.shortcut), badge_bg, badge_fg));
                }
                if !p.vars.is_empty() {
                    top_line =
                        top_line.child(pill(plural(p.vars.len(), "var"), badge_bg, badge_fg));
                }

                let mut item = col()
                    .key(format!("prompt-row-{p_idx}"))
                    .role("option")
                    .label(&p.name)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(2.0)
                    .radius(8.0)
                    .fill(row_bg)
                    .child(top_line)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.query.focused = true;
                        if s.picked == row_idx {
                            s.copy_selected(tx);
                        } else {
                            s.picked = row_idx;
                        }
                    });
                let summary = p.summary();
                if !summary.is_empty() {
                    item = item.child(
                        text(summary)
                            .font(font_size(type_::LABEL, 11.5))
                            .color(sub_col)
                            .truncate(),
                    );
                }
                list = list.child(item);
            }
        }

        let left_pane = col()
            .key("list-pane")
            .w(290.0)
            .h_full()
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list);

        // Right preview pane
        let right_pane = if let Some(p) = selected_prompt {
            let mut meta_row = row().w_full().gap(6.0).center_y();
            if !p.shortcut.is_empty() {
                meta_row =
                    meta_row.child(pill(format!(":{}", p.shortcut), accent.alpha(0.18), accent));
            }
            for tag in &p.tags {
                meta_row = meta_row.child(pill(
                    format!("#{tag}"),
                    if dark {
                        Color::WHITE.alpha(0.07)
                    } else {
                        Color::BLACK.alpha(0.06)
                    },
                    t.text_secondary,
                ));
            }

            let preview_bg = if dark {
                Color::BLACK.alpha(0.24)
            } else {
                Color::BLACK.alpha(0.035)
            };

            let mut preview_col = col()
                .key("preview-pane")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .min_h(0.0)
                .padding(16.0)
                .gap(10.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .center_y()
                        .gap(8.0)
                        .child(
                            text(&p.name)
                                .font(font_size(type_::TITLE, 15.0))
                                .color(t.text)
                                .truncate(),
                        )
                        .child(spacer())
                        .child(
                            action_button("edit-selected-btn", "Edit", false, t, accent, dark)
                                .on_press(|s: &mut State| s.enter_edit_selected()),
                        ),
                );

            if !p.description.is_empty() {
                preview_col = preview_col.child(
                    text(&p.description)
                        .font(font_size(type_::LABEL, 12.0))
                        .color(t.text_secondary)
                        .w_full()
                        .wrap(),
                );
            }
            if !p.shortcut.is_empty() || !p.tags.is_empty() {
                preview_col = preview_col.child(meta_row.flex_wrap());
            }

            let body_box = col()
                .key("preview-body")
                .w_full()
                .min_w(0.0)
                .grow(1.0)
                .min_h(0.0)
                .padding(12.0)
                .radius(radius::SM)
                .fill(preview_bg)
                .border(1.0, t.separator)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(&p.body)
                        .font(font_size_lh(type_::BODY, 13.0, 20.0))
                        .color(t.text)
                        .w_full()
                        .wrap(),
                );
            preview_col = preview_col.child(body_box);

            if !p.vars.is_empty() {
                let mut vars_row = row()
                    .w_full()
                    .min_w(0.0)
                    .flex_wrap()
                    .gap(6.0)
                    .center_y()
                    .child(
                        text("Vars:")
                            .font(font_size(type_::LABEL, 11.0))
                            .color(t.text_secondary),
                    );
                for v in &p.vars {
                    vars_row = vars_row.child(pill(v.label(), accent.alpha(0.15), accent));
                }
                preview_col = preview_col.child(vars_row);
            }

            let mut actions = row().gap(8.0).center_y();
            if !p.vars.is_empty() {
                actions = actions.child(
                    action_button("fill-vars-btn", "Fill Vars ⇥", false, t, accent, dark)
                        .on_press(|s: &mut State, tx: &mut Tx| s.fill_selected(tx)),
                );
            }
            actions = actions.child(
                action_button("activate-btn", "Copy Prompt ↵", true, t, accent, dark)
                    .on_press(|s: &mut State, tx: &mut Tx| s.copy_selected(tx)),
            );
            preview_col = preview_col.child(
                row()
                    .w_full()
                    .center_y()
                    .child(
                        text(
                            p.path
                                .as_ref()
                                .map(|path| compact_path(path))
                                .unwrap_or_else(|| compact_path(&s.prompts_dir)),
                        )
                        .font(font_size(type_::LABEL, 11.0))
                        .color(t.text_secondary.alpha(0.75))
                        .truncate(),
                    )
                    .child(spacer())
                    .child(actions),
            );
            preview_col
        } else {
            col()
                .key("preview-empty")
                .grow(1.0)
                .h_full()
                .center()
                .child(
                    text("Select a prompt to preview")
                        .font(type_::BODY)
                        .color(t.text_secondary),
                )
        };

        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(left_pane)
            .child(el().w(1.0).h_full().fill(t.separator))
            .child(right_pane)
    };

    let footer = footer_bar(
        s,
        t,
        dark,
        vec![
            ("↑↓", "Select"),
            ("↵", "Copy"),
            ("Tab", "Fill vars"),
            (&*format!("{MOD}N"), "New"),
            (&*format!("{MOD}E"), "Edit"),
            ("Esc", "Close"),
        ],
    );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(el().h(1.0).w_full().fill(t.separator))
        .child(body)
        .child(el().h(1.0).w_full().fill(t.separator))
        .child(footer)
}

fn fill_view(s: &State, t: Theme, accent: Color, dark: bool) -> El {
    let Some(prompt) = s.prompts.get(s.fill_prompt_idx) else {
        return col().w_full().grow(1.0);
    };

    let back_btn = action_button("fill-back-btn", "← Back", false, t, accent, dark)
        .on_press(|s: &mut State| s.back_to_search());

    let copy_btn = action_button("fill-copy-btn", "Copy Prompt ↵", true, t, accent, dark)
        .on_press(|s: &mut State, tx: &mut Tx| s.commit_fill(tx));

    let header = row()
        .key("fill-header")
        .h(52.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .window_drag()
        .child(back_btn)
        .child(
            text(&prompt.name)
                .font(font_size(type_::TITLE, 15.0))
                .color(t.text),
        )
        .child(pill(
            plural(prompt.vars.len(), "var"),
            accent.alpha(0.16),
            accent,
        ))
        .child(spacer())
        .child(copy_btn);

    let field_count = prompt.vars.len();
    let mut fields_col = col().key("fill-fields").w_full().gap(8.0);
    for (i, var) in prompt.vars.iter().enumerate() {
        let Some(edit) = s.fill_fields.get(i) else {
            continue;
        };
        let label = var.label();
        let placeholder = if var.default.is_empty() {
            format!("Enter {label}…")
        } else {
            format!("Default: {}", var.default)
        };
        let mut input = text_input(edit, font_size_lh(type_::BODY, 13.0, 20.0))
            .key(format!("var-input-{i}"))
            .label(&label)
            .single_line()
            .w_full()
            .h(34.0)
            .px(10.0)
            .py(6.0)
            .radius(radius::SM)
            .fill(t.bg)
            .border(1.0, t.separator)
            .focus_border(accent)
            .color(t.text)
            .placeholder(placeholder, t.text_secondary.alpha(0.7))
            .on_edit(move |s: &mut State| &mut s.fill_fields[i])
            .on_input_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                if is_primary_mod(ev) && ev.key == Key::Enter {
                    s.commit_fill(tx);
                    return true;
                }
                match ev.key {
                    Key::Escape => {
                        s.back_to_search();
                        true
                    }
                    Key::Tab if field_count > 1 => {
                        let next = if ev.mods.shift {
                            (i + field_count - 1) % field_count
                        } else {
                            (i + 1) % field_count
                        };
                        s.set_fill_focus(next);
                        true
                    }
                    Key::Down if field_count > 1 => {
                        s.set_fill_focus((i + 1) % field_count);
                        true
                    }
                    Key::Up if field_count > 1 => {
                        s.set_fill_focus((i + field_count - 1) % field_count);
                        true
                    }
                    _ => false,
                }
            })
            .on_submit(move |s: &mut State, tx: &mut Tx| {
                s.commit_fill(tx);
            });
        if i == 0 {
            input = input.autofocus();
        }

        fields_col = fields_col.child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    row().w(110.0).child(
                        text(label)
                            .font(font_size(type_::LABEL, 11.5))
                            .color(t.text_secondary)
                            .truncate(),
                    ),
                )
                .child(col().grow(1.0).child(input)),
        );
    }

    let rendered = s.rendered_fill_text();
    let preview_bg = if dark {
        Color::BLACK.alpha(0.24)
    } else {
        Color::BLACK.alpha(0.035)
    };
    let preview_box = col()
        .key("fill-preview")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(96.0)
        .padding(12.0)
        .gap(6.0)
        .radius(radius::SM)
        .fill(preview_bg)
        .border(1.0, t.separator)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text("LIVE EXPANDED PREVIEW")
                .font(font_size(type_::LABEL, 10.0))
                .color(t.text_secondary.alpha(0.8)),
        )
        .child(
            text(rendered)
                .font(font_size_lh(type_::BODY, 13.0, 20.0))
                .color(t.text)
                .w_full()
                .wrap(),
        );

    let content = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(fields_col)
        .child(preview_box);

    let footer = footer_bar(
        s,
        t,
        dark,
        vec![
            ("Tab / ↑↓", "Next field"),
            ("↵", "Copy"),
            ("Esc", "Back"),
        ],
    );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(el().h(1.0).w_full().fill(t.separator))
        .child(content)
        .child(el().h(1.0).w_full().fill(t.separator))
        .child(footer)
}

fn editor_view(s: &State, t: Theme, accent: Color, dark: bool) -> El {
    let title = if s.edit_existing_path.is_some() {
        "Edit Prompt Template"
    } else {
        "New Prompt Template"
    };

    let cancel_btn = action_button("editor-cancel-btn", "← Cancel", false, t, accent, dark)
        .on_press(|s: &mut State| s.back_to_search());
    let save_btn = action_button("editor-save-btn", "Save .md", true, t, accent, dark)
        .on_press(|s: &mut State| s.save_editor());

    let header = row()
        .key("editor-header")
        .h(52.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .window_drag()
        .child(cancel_btn)
        .child(
            text(title)
                .font(font_size(type_::TITLE, 15.0))
                .color(t.text),
        )
        .child(spacer())
        .child(save_btn);

    let styled_line = |key: &'static str,
                       label: &'static str,
                       edit: &TextEdit,
                       ph: &'static str,
                       getter: fn(&mut State) -> &mut TextEdit| {
        text_input(edit, font_size_lh(type_::BODY, 13.0, 20.0))
            .key(key)
            .label(label)
            .single_line()
            .w_full()
            .h(34.0)
            .px(10.0)
            .py(6.0)
            .radius(radius::SM)
            .fill(t.bg)
            .border(1.0, t.separator)
            .focus_border(accent)
            .color(t.text)
            .placeholder(ph, t.text_secondary.alpha(0.7))
            .on_edit(getter)
            .on_input_key(|s: &mut State, ev: &KeyEvent, _| match ev.key {
                Key::Escape => {
                    s.back_to_search();
                    true
                }
                Key::Enter if is_primary_mod(ev) => {
                    s.save_editor();
                    true
                }
                _ => false,
            })
    };

    let name_field = styled_line(
        "edit-name",
        "Name",
        &s.edit_name,
        "e.g. Browse Chrome",
        |s| &mut s.edit_name,
    );
    let shortcut_field = styled_line(
        "edit-shortcut",
        "Shortcut",
        &s.edit_shortcut,
        "e.g. br",
        |s| &mut s.edit_shortcut,
    );
    let desc_field = styled_line(
        "edit-description",
        "Description",
        &s.edit_description,
        "One-line summary shown in list",
        |s| &mut s.edit_description,
    );
    let tags_field = styled_line(
        "edit-tags",
        "Tags",
        &s.edit_tags,
        "comma, separated, tags",
        |s| &mut s.edit_tags,
    );

    let body_field = text_input(&s.edit_body, font_size_lh(type_::BODY, 13.0, 20.0))
        .key("edit-body")
        .label("Prompt body")
        .w_full()
        .grow(1.0)
        .min_h(110.0)
        .padding(10.0)
        .radius(radius::SM)
        .fill(t.bg)
        .border(1.0, t.separator)
        .focus_border(accent)
        .color(t.text)
        .placeholder(
            "Write prompt text. Use {{var}} or {{var:default}} for fillable placeholders…",
            t.text_secondary.alpha(0.7),
        )
        .on_edit(|s: &mut State| &mut s.edit_body)
        .on_input_key(|s: &mut State, ev: &KeyEvent, _| match ev.key {
            Key::Escape => {
                s.back_to_search();
                true
            }
            Key::Enter if is_primary_mod(ev) => {
                s.save_editor();
                true
            }
            _ => false,
        });

    let top_row = row()
        .w_full()
        .gap(10.0)
        .child(
            col()
                .grow(2.0)
                .gap(4.0)
                .child(
                    text("Name")
                        .font(font_size(type_::LABEL, 11.0))
                        .color(t.text_secondary),
                )
                .child(name_field),
        )
        .child(
            col()
                .grow(1.0)
                .gap(4.0)
                .child(
                    text("Shortcut (:alias)")
                        .font(font_size(type_::LABEL, 11.0))
                        .color(t.text_secondary),
                )
                .child(shortcut_field),
        );

    let second_row = row()
        .w_full()
        .gap(10.0)
        .child(
            col()
                .grow(2.0)
                .gap(4.0)
                .child(
                    text("Description")
                        .font(font_size(type_::LABEL, 11.0))
                        .color(t.text_secondary),
                )
                .child(desc_field),
        )
        .child(
            col()
                .grow(1.0)
                .gap(4.0)
                .child(
                    text("Tags")
                        .font(font_size(type_::LABEL, 11.0))
                        .color(t.text_secondary),
                )
                .child(tags_field),
        );

    let form = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(10.0)
        .child(top_row)
        .child(second_row)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(4.0)
                .child(
                    text("Template body ({{var}} or {{var:default}})")
                        .font(font_size(type_::LABEL, 11.0))
                        .color(t.text_secondary),
                )
                .child(body_field),
        );

    let footer = footer_bar(
        s,
        t,
        dark,
        vec![(&*format!("{MOD}↵"), "Save .md"), ("Esc", "Cancel")],
    );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(el().h(1.0).w_full().fill(t.separator))
        .child(form)
        .child(el().h(1.0).w_full().fill(t.separator))
        .child(footer)
}

fn footer_bar(s: &State, t: Theme, dark: bool, hints: Vec<(&str, &str)>) -> El {
    let mut bar = row().key("footer").h(34.0).px(14.0).gap(12.0).center_y();
    for (k, desc) in hints {
        bar = bar.child(kbd_hint(k, desc, t, dark));
    }
    bar = bar.child(spacer());
    if let Some(msg) = &s.status {
        let ok_green = Color {
            r: 0.25,
            g: 0.80,
            b: 0.48,
            a: 1.0,
        };
        let col = if msg.starts_with('✓') {
            ok_green
        } else {
            tok::accent(0, dark)
        };
        bar = bar.child(pill(msg.clone(), col.alpha(0.16), col));
    } else {
        bar = bar.child(
            text(compact_path(&s.prompts_dir))
                .font(font_size(type_::LABEL, 11.0))
                .color(t.text_secondary.alpha(0.65))
                .truncate(),
        );
    }
    bar
}

fn on_global_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        s.handle_escape(tx);
        return true;
    }
    if s.mode == Mode::Fill && ev.key == Key::Enter {
        s.commit_fill(tx);
        return true;
    }
    if s.mode == Mode::Search && !s.query.focused {
        if is_primary_mod(ev)
            && let Key::Text(ref ch) = ev.key
        {
            match ch.to_ascii_lowercase().as_str() {
                "n" => {
                    s.enter_new_editor();
                    return true;
                }
                "e" => {
                    s.enter_edit_selected();
                    return true;
                }
                "r" => {
                    s.reload();
                    return true;
                }
                _ => {}
            }
        }
        match ev.key {
            Key::Down => {
                s.move_selection(1, tx);
                return true;
            }
            Key::Up => {
                s.move_selection(-1, tx);
                return true;
            }
            Key::Enter => {
                s.copy_selected(tx);
                return true;
            }
            Key::Tab => {
                if let Some(idx) = s.selected_prompt_index()
                    && !s.prompts[idx].vars.is_empty()
                {
                    s.enter_fill(idx);
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn main() {
    // Parse before Rune starts: Rune answers `--help` itself, and the state is built lazily.
    let _ = CLI.set(CliConfig::from_args());

    // Keep at most one interactive window alive; a second launch toggles the first closed.
    let mut instance_guard = if single_instance::is_headless_invocation(std::env::args()) {
        None
    } else {
        match single_instance::acquire_at(single_instance::default_socket_path()) {
            Ok(single_instance::AcquireResult::Primary(guard)) => Some(guard),
            Ok(single_instance::AcquireResult::SignaledExisting) => return,
            Err(_) => None,
        }
    };

    let spec = AppSpec::<State> {
        scenes: &[
            ("search", |s| {
                *s = State::new(CliConfig::default()).with_demo_prompts();
                s.picked = 0;
            }),
            ("demo", |s| {
                *s = State::new(CliConfig {
                    stay_open: true,
                    ..CliConfig::default()
                })
                .with_demo_prompts();
                s.picked = 1; // Start on "Browse Chrome" so searching ":zero" visibly jumps to "Make No Mistakes"
            }),
            ("search-filtered", |s| {
                *s = State::new(CliConfig::default()).with_demo_prompts();
                s.query = TextEdit::new("zero");
                s.query.focused = true;
            }),
            ("fill", |s| {
                *s = State::new(CliConfig::default()).with_demo_prompts();
                s.enter_fill(0); // Make No Mistakes
                s.fill_fields[0] = TextEdit::new("prod-payments-db");
                s.fill_fields[1] = TextEdit::new("the entire Friday deploy");
                s.fill_fields[1].focused = true;
                s.fill_fields[0].focused = false;
            }),
            ("editor", |s| {
                *s = State::new(CliConfig::default()).with_demo_prompts();
                s.enter_edit_selected();
            }),
            ("light", |s| {
                *s = State::new(CliConfig {
                    force_light: true,
                    ..CliConfig::default()
                })
                .with_demo_prompts();
                s.picked = 0;
            }),
        ],
        ..AppSpec::new(
            "Prompt Palette",
            (700.0, 460.0),
            || State::new(CLI.get().cloned().unwrap_or_default()),
            view,
        )
    };

    let app = App::new(spec).on_key_capture(on_global_key);
    let handle = app.handle();
    if let Some(guard) = instance_guard.as_mut() {
        guard.spawn_listener(move || handle.quit());
    }
    let options = if cfg!(target_os = "macos") {
        WindowOptions::launcher_panel()
    } else {
        WindowOptions::default()
            .borderless(true)
            .transparent(true)
            .resizable(true)
            .min_size((520.0, 340.0))
    };

    rune::run_windows(move |_| vec![WindowSpec::from_app("palette", app).options(options)]);
    drop(instance_guard);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn demo_state() -> State {
        State::new(CliConfig {
            stay_open: false,
            ..CliConfig::default()
        })
        .with_demo_prompts()
    }

    #[test]
    fn renders_search_filters_and_copies_prompt_without_vars() {
        let mut rt = Runtime::new(
            demo_state(),
            view,
            (700.0, 460.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        assert!(rt.find("query").is_some());
        assert!(rt.find("prompt-row-0").is_some());

        // Filter to "up" -> matches "Upgrade & Switch" (0 vars)
        rt.update(|s, _| {
            s.query = TextEdit::new("up");
            s.picked = 0;
        });
        rt.frame(0.05);
        assert_eq!(rt.state.selected_prompt_index(), Some(3));

        // Activate -> copies immediately and quits
        rt.update(|s, tx| s.copy_selected(tx));
        rt.frame(0.1);
        assert!(
            rt.state
                .last_copied
                .as_deref()
                .unwrap()
                .contains("just switch")
        );
        assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
    }

    #[test]
    fn enter_copies_parameterized_prompt_immediately_with_defaults() {
        let mut rt = runtime(demo_state());
        // Make No Mistakes (index 0) has 4 vars with defaults.
        press(&mut rt, Key::Enter, false);
        assert_eq!(rt.state.mode, Mode::Search);
        let copied = rt.state.last_copied.as_deref().unwrap();
        assert!(copied.contains("production"));
        assert!(copied.contains("on-call Karan"));
        assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
    }

    #[test]
    fn tab_opens_fill_mode_and_enter_from_first_field_copies() {
        let mut rt = runtime(demo_state());
        press(&mut rt, Key::Tab, false);
        assert_eq!(rt.state.mode, Mode::Fill);
        assert!(rt.state.fill_fields[0].focused);
        rt.update(|s, _| {
            s.fill_fields[0] = TextEdit::new("prod-db");
            s.fill_fields[0].focused = true;
        });
        rt.frame(0.0);
        press(&mut rt, Key::Enter, false);
        assert!(rt.state.last_copied.as_deref().unwrap().contains("prod-db"));
        assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
    }

    fn runtime(state: State) -> Runtime<State> {
        let mut rt = Runtime::new(
            state,
            view,
            (700.0, 460.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        rt.window_focus(true);
        rt
    }

    fn press(rt: &mut Runtime<State>, key: Key, shift: bool) {
        rt.key(KeyEvent {
            key,
            mods: rune::Mods {
                shift,
                ..rune::Mods::default()
            },
        });
        rt.frame(0.0);
    }

    #[test]
    fn arrow_keys_wrap_through_the_filtered_list() {
        let mut rt = runtime(demo_state());
        let n = rt.state.prompts.len();
        press(&mut rt, Key::Up, false);
        assert_eq!(rt.state.picked, n - 1);
        press(&mut rt, Key::Down, false);
        assert_eq!(rt.state.picked, 0);

        // A stale `picked` past a shorter result list still moves from the visible row.
        rt.update(|s, _| {
            s.query = TextEdit::new("ops");
            s.query.focused = true;
            s.picked = 99;
        });
        rt.frame(0.0);
        let hits = rt.state.filtered().len();
        assert!(hits >= 2);
        press(&mut rt, Key::Down, false);
        assert_eq!(rt.state.picked, 0);
    }

    #[test]
    fn escape_steps_back_from_fill_and_closes_immediately_from_search() {
        let mut rt = runtime(demo_state());
        rt.update(|s, tx| {
            s.query = TextEdit::new(":zero");
            s.query.focused = true;
            s.fill_selected(tx);
        });
        rt.frame(0.0);
        assert_eq!(rt.state.mode, Mode::Fill);
        assert!(rt.state.fill_fields[0].focused);

        press(&mut rt, Key::Escape, false);
        assert_eq!(rt.state.mode, Mode::Search);
        assert!(rt.state.query.focused);
        assert_eq!(rt.state.query.text, ":zero");
        assert_eq!(rt.shell_request, None);

        // Esc in Search closes immediately even when a query is present.
        press(&mut rt, Key::Escape, false);
        assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
    }

    #[test]
    fn escape_closes_even_when_search_input_is_unfocused() {
        let mut rt = runtime(demo_state());
        rt.update(|s, _| s.query.focused = false);
        rt.frame(0.0);
        press(&mut rt, Key::Escape, false);
        assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
    }

    #[test]
    fn tab_and_shift_tab_cycle_fill_fields() {
        let mut rt = runtime(demo_state());
        rt.update(|s, _| s.enter_fill(0));
        rt.frame(0.0);
        let n = rt.state.fill_fields.len();
        assert!(n > 2);
        press(&mut rt, Key::Tab, false);
        assert!(rt.state.fill_fields[1].focused);
        press(&mut rt, Key::Tab, true);
        press(&mut rt, Key::Tab, true);
        assert!(rt.state.fill_fields[n - 1].focused);
        assert_eq!(rt.state.fill_fields.iter().filter(|f| f.focused).count(), 1);
    }

    #[test]
    fn editor_save_keeps_unknown_frontmatter_and_strips_shortcut_prefix() {
        let dir =
            std::env::temp_dir().join(format!("prompt-palette-editor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("review.md");
        std::fs::write(&path, "---\nargument-hint: <pr>\n---\nReview $1\n").unwrap();

        let mut state = State::new(CliConfig {
            prompts_dir: Some(dir.clone()),
            ..CliConfig::default()
        });
        state.headless_copy = true;
        state.enter_edit_selected();
        assert_eq!(state.mode, Mode::Editor);
        state.edit_shortcut = TextEdit::new(":rv");
        state.save_editor();
        assert_eq!(state.mode, Mode::Search);
        assert!(!state.edit_body.focused);

        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            saved,
            "---\nshortcut: rv\nargument-hint: <pr>\n---\nReview $1\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_walks_editor_fields_in_order() {
        let mut rt = runtime(demo_state());
        rt.update(|s, _| s.enter_new_editor());
        rt.frame(0.0);
        let focused = |s: &State| {
            [
                s.edit_name.focused,
                s.edit_shortcut.focused,
                s.edit_description.focused,
                s.edit_tags.focused,
                s.edit_body.focused,
            ]
            .iter()
            .position(|f| *f)
        };
        for expected in 0..5 {
            assert_eq!(focused(&rt.state), Some(expected));
            press(&mut rt, Key::Tab, false);
        }
        assert!(
            rt.state.edit_body.text.is_empty(),
            "Tab must not insert into the body"
        );
    }

    #[test]
    fn fill_labels_show_pi_placeholders_as_written() {
        let mut state = demo_state();
        state.prompts = vec![PromptTemplate::from_parts(
            "Args",
            "",
            "",
            vec![],
            "Do $1 with $@",
            None,
        )];
        let mut rt = runtime(state);
        rt.update(|s, _| s.enter_fill(0));
        rt.frame(0.0);
        assert!(rt.find("var-input-1").is_some());
        let labels: Vec<String> = rt.state.prompts[0].vars.iter().map(|v| v.label()).collect();
        assert_eq!(labels, vec!["$1", "$@"]);
    }

    #[test]
    fn enters_fill_mode_substitutes_vars_and_copies() {
        let mut rt = Runtime::new(
            demo_state(),
            view,
            (700.0, 460.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        // Select "Make No Mistakes" (index 0) and open Fill Variables
        rt.update(|s, tx| {
            s.picked = 0;
            s.fill_selected(tx);
        });
        rt.frame(0.05);
        assert_eq!(rt.state.mode, Mode::Fill);
        assert!(rt.find("var-input-0").is_some());
        assert!(rt.find("var-input-1").is_some());

        // Fill target and commit
        rt.update(|s, tx| {
            s.fill_fields[0] = TextEdit::new("prod-payments");
            s.commit_fill(tx);
        });
        rt.frame(0.1);
        let copied = rt.state.last_copied.as_deref().unwrap();
        assert!(copied.contains("prod-payments"));
        assert!(copied.contains("on-call Karan"));
        assert_eq!(rt.shell_request, Some(rune::Shell::Quit));
    }
}
