use gpui::*;
use gpui_component::{
    Sizable as _, Theme, input::{
        Copy as CopyAction,
        Cut as CutAction,
        Editor,
        EditorState,
        Input,
        InputEvent,
        InputState,
        Paste as PasteAction,
        Replace as ReplaceInputAction,
        Search as SearchAction,
        SelectAll as SelectAllAction,
        Position,
    }
};
use std::path::PathBuf;
use tracing::{debug, warn, info};
use crate::ExportPdfAction;

mod fps;
mod pdf;
mod types;

pub use fps::FpsTracker;
pub use types::{LineEnding, Encoding};

mod history;
use history::History;

// Actions
actions!(editor, [UndoAction, RedoAction, NormalizePasteAction]);

/// Main text editor component with multi-line input, undo/redo, and status bar.
pub struct TextEditor {
    /// The underlying input state entity.
    pub(crate) input_state: Entity<EditorState>,
    /// Path to the currently open file, if any.
    pub(crate) current_file: Option<PathBuf>,
    encoding: Encoding,
    line_ending: LineEnding,
    /// Whether soft wrap is enabled.
    pub(crate) soft_wrap: bool,
    /// Whether the content allows edits.
    #[allow(dead_code)]
    pub read_only: bool,
    /// Whether the content has unsaved changes.
    pub is_dirty: bool,
    /// Whether to ignore input events (e.g. during file load).
    ignore_input_events: bool,
    /// Whether the status bar is visible.
    pub(crate) show_status_bar: bool,
    /// Whether the line-number gutter is visible.
    pub(crate) show_line_numbers: bool,
    /// Editor font size in pixels.
    pub(crate) font_size: f32,
    /// Editor font family name.
    pub(crate) font_family: SharedString,
    /// Line height as a multiple of the font size.
    pub(crate) line_height: f32,
    /// Input state for the go-to-line bar, when open.
    goto_line_input: Option<Entity<InputState>>,
    goto_line_subscription: Option<Subscription>,
    fps_tracker: FpsTracker,
    history: History,
    _subscriptions: Vec<Subscription>,
}

impl TextEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, initial_text: String) -> Self {
        // Code-editor state in plain-text mode: no highlighting or folding,
        // but a line-number gutter, soft wrap and the search/replace panel.
        let input_state = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .folding(false)
                .line_number(true)
                .searchable(true)
                .soft_wrap(true)
        });

        // Set initial text if provided
        if !initial_text.is_empty() {
            input_state.update(cx, |state, cx| {
                state.set_value(&initial_text, window, cx);
            });
        }

        // Subscribe to input events
        let _subscriptions = vec![
            cx.subscribe_in(&input_state, window, {
                move |this, _, _ev: &InputEvent, _window, cx| {
                    if !this.ignore_input_events {
                        // Capture snapshot
                        let state = this.input_state.read(cx);
                        let text = state.value().to_string();
                        let cursor = state.cursor();
                        
                        this.history.push(text, cursor, cursor);
                        this.update_dirty_state(cx);
                    }
                    cx.notify();
                }
            })
        ];

        Self {
            input_state,
            current_file: None,
            encoding: Encoding::default(),
            line_ending: LineEnding::default(),
            soft_wrap: true,
            read_only: false,
            is_dirty: false,
            ignore_input_events: false,
            show_status_bar: true,
            show_line_numbers: true,
            font_size: 14.0,
            font_family: "Arial".into(),
            line_height: 1.5,
            goto_line_input: None,
            goto_line_subscription: None,
            fps_tracker: FpsTracker::new(),
            history: History::new(),
            _subscriptions,
        }
    }

    pub fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>, content: Option<String>) -> anyhow::Result<()> {
        let content = match content {
            Some(c) => c,
            None => std::fs::read_to_string(&path)?,
        };
        let content = normalize_tabs(&content);

        self.ignore_input_events = true;
        self.input_state.update(cx, |state, cx| {
            state.set_value(&content, window, cx);
        });
        
        // Reset ignore flag on next frame strictly to catch deferred events
        cx.on_next_frame(window, |this: &mut Self, _window: &mut Window, _cx| {
            this.ignore_input_events = false;
        });

        self.current_file = Some(path);
        self.line_ending = LineEnding::detect(&content);
        self.encoding = Encoding::default();
        
        self.history.clear(content);
        self.update_dirty_state(cx);
        
        cx.notify();
        Ok(())
    }

    /// Mark as saved (clears dirty flag).
    pub fn mark_clean(&mut self) {
        self.history.mark_saved();
        self.is_dirty = false;
    }

    pub fn close_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Clear the editor content
        self.ignore_input_events = true;
        self.input_state.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        
        // Reset ignore flag on next frame
        cx.on_next_frame(window, |this: &mut Self, _window: &mut Window, _cx| {
            this.ignore_input_events = false;
        });

        // Clear current file reference
        self.current_file = None;
        self.line_ending = LineEnding::default();
        self.encoding = Encoding::default();
        
        self.history.clear(String::new());
        self.update_dirty_state(cx);
        
        cx.notify();
    }

    #[allow(dead_code)]
    pub fn set_text(&mut self, content: String, window: &mut Window, cx: &mut Context<Self>) {
        debug!(
            len = content.len(),
            path = ?self.current_file,
            "Setting editor text"
        );
        self.input_state.update(cx, |state, cx| {
            state.set_value(&content, window, cx);
        });
        self.line_ending = LineEnding::detect(&content);
        self.encoding = Encoding::default();
        cx.notify();
    }

    // --- Input Actions ---
    // Focus the input and dispatch an action to it.

    pub fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_to_input(&CopyAction, window, cx);
    }

    pub fn cut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_to_input(&CutAction, window, cx);
    }

    pub fn paste(&mut self, _: &NormalizePasteAction, window: &mut Window, cx: &mut Context<Self>) {
        // Normalize tabs in clipboard content before pasting
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                let normalized = normalize_tabs(&text);
                cx.write_to_clipboard(ClipboardItem::new_string(normalized));
            }
        }
        self.dispatch_to_input(&PasteAction, window, cx);
    }

    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_to_input(&SelectAllAction, window, cx);
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_to_input(&SearchAction, window, cx);
    }

    pub fn open_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_to_input(&ReplaceInputAction, window, cx);
    }

    /// Insert current date/time at the cursor (Notepad-style F5).
    pub fn insert_datetime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stamp = chrono::Local::now().format("%H:%M %d/%m/%Y").to_string();
        self.input_state.update(cx, |state, cx| {
            state.insert(stamp, window, cx);
        });
    }

    /// Toggle line endings between CRLF and LF, converting the buffer.
    pub fn toggle_line_ending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input_state.read(cx).value().to_string();
        let cursor = self.input_state.read(cx).cursor_position();
        // Normalize all endings first, then apply the toggled style.
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let (new_ending, new_text) = match self.line_ending {
            LineEnding::Crlf => (LineEnding::Lf, normalized),
            _ => (LineEnding::Crlf, normalized.replace('\n', "\r\n")),
        };
        self.line_ending = new_ending;
        self.input_state.update(cx, |state, cx| {
            state.set_value(&new_text, window, cx);
            state.set_cursor_position(cursor, window, cx);
        });
        cx.notify();
    }

    /// Open the go-to-line bar (Ctrl+G).
    pub fn open_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx));
        input.read(cx).focus_handle(cx).focus(window, cx);
        self.goto_line_subscription = Some(cx.subscribe_in(&input, window, {
            move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let line = input.read(cx).value().trim().parse::<u32>().ok();
                    if let Some(line) = line {
                        let target = line.saturating_sub(1);
                        this.input_state.update(cx, |state, cx| {
                            state.set_cursor_position(Position { line: target, character: 0 }, window, cx);
                        });
                    }
                    this.close_goto_line(window, cx);
                }
            }
        }));
        self.goto_line_input = Some(input);
        cx.notify();
    }

    fn close_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_line_input = None;
        self.goto_line_subscription = None;
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Focus input and dispatch action.
    fn dispatch_to_input(&self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.focus_handle(cx);
        focus.focus(window, cx);
        focus.dispatch_action(action, window, cx);
    }

    pub fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.soft_wrap = !self.soft_wrap;
        self.input_state.update(cx, |state, cx| {
            state.set_soft_wrap(self.soft_wrap, window, cx);
        });
        cx.notify();
    }

    pub fn toggle_status_bar(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.show_status_bar = !self.show_status_bar;
        cx.notify();
    }

    /// Show or hide the line-number gutter.
    pub fn set_line_numbers(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_line_numbers = show;
        self.input_state.update(cx, |state, cx| {
            state.set_line_number(show, window, cx);
        });
        cx.notify();
    }

    pub fn undo(&mut self, _: &UndoAction, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.history.undo() {
            let text = snapshot.text.clone();
            // Ignore input events while restoring state
            self.ignore_input_events = true;
            self.input_state.update(cx, |state, cx| {
                state.set_value(&text, window, cx);
                let pos = Self::offset_to_position(&text, snapshot.cursor_head);
                state.set_cursor_position(pos, window, cx);
            });
            cx.on_next_frame(window, |this: &mut Self, _window, _cx| {
                this.ignore_input_events = false;
            });
            self.update_dirty_state(cx);
        }
    }

    fn offset_to_position(text: &str, offset: usize) -> Position {
        let mut line = 0;
        let mut character = 0;
        
        for (i, c) in text.char_indices() {
            if i >= offset { break; }
            if c == '\n' {
                line += 1;
                character = 0;
            } else {
                character += 1;
            }
        }
        Position { line, character }
    }

    pub fn redo(&mut self, _: &RedoAction, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.history.redo() {
            let text = snapshot.text.clone();
            self.ignore_input_events = true;
            self.input_state.update(cx, |state, cx| {
                state.set_value(&text, window, cx);
                let pos = Self::offset_to_position(&text, snapshot.cursor_head);
                state.set_cursor_position(pos, window, cx);
            });
            cx.on_next_frame(window, |this: &mut Self, _window, _cx| {
                this.ignore_input_events = false;
            });
            self.update_dirty_state(cx);
        }
    }

    fn update_dirty_state(&mut self, cx: &mut Context<Self>) {
        let dirty = self.history.is_dirty();
        if self.is_dirty != dirty {
            self.is_dirty = dirty;
            cx.notify();
        }
    }

    /// Export to PDF via save dialog.
    pub fn export_pdf(&mut self, _: &ExportPdfAction, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.input_state.read(cx).value().to_string();
        let filename = self.current_file
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("Untitled")
            .to_string();
        
        // Get theme colors for PDF
        let theme = Theme::global(cx);
        let bg = theme.colors.background;
        let fg = theme.colors.foreground;
        
        // Convert HSLA to RGB (0-255)
        let bg_rgb = hsla_to_rgb_u8(bg);
        let fg_rgb = hsla_to_rgb_u8(fg);
        
        let config = pdf::PdfConfig {
            font_size: 12.0,
            margin: 72.0, // 1 inch in points
            header: Some(format!("{} - {}", filename, current_date())),
            background_rgb: bg_rgb,
            text_rgb: fg_rgb,
        };
        
        // Spawn async task to show save dialog and export
        cx.spawn_in(window, move |_this, cx: &mut AsyncWindowContext| {
            let mut cx = cx.clone();
            async move {
                let dialog_task = cx.background_spawn(async move {
                    let mut path = PathBuf::from(&filename);
                    path.set_extension("pdf");
                    rfd::AsyncFileDialog::new()
                        .add_filter("PDF", &["pdf"])
                        .set_file_name(path.file_name().unwrap().to_str().unwrap())
                        .save_file()
                        .await
                        .map(|f| f.path().to_path_buf())
                });
                
                if let Some(path) = dialog_task.await {
                    info!(path = ?path, "Exporting to PDF");
                    match pdf::export_to_pdf(&content, &path, &config) {
                        Ok(_) => info!("PDF export completed"),
                        Err(e) => warn!(error = %e, "PDF export failed"),
                    }
                }
                let _ = cx.update(|_, _| {});
            }
        })
        .detach();
    }
}

/// HSLA to RGB (0-255).
fn hsla_to_rgb_u8(hsla: Hsla) -> (u8, u8, u8) {
    let h = hsla.h;
    let s = hsla.s;
    let l = hsla.l;
    
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        
        let hue_to_rgb = |p: f32, q: f32, mut t: f32| -> f32 {
            if t < 0.0 { t += 1.0; }
            if t > 1.0 { t -= 1.0; }
            if t < 1.0 / 6.0 { return p + (q - p) * 6.0 * t; }
            if t < 1.0 / 2.0 { return q; }
            if t < 2.0 / 3.0 { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
            p
        };
        
        (
            hue_to_rgb(p, q, h + 1.0 / 3.0),
            hue_to_rgb(p, q, h),
            hue_to_rgb(p, q, h - 1.0 / 3.0),
        )
    };
    
    ((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// Current date as YYYY-MM-DD.
fn current_date() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Focusable for TextEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input_state.read(cx).focus_handle(cx)
    }
}

impl Render for TextEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Only request continuous animation frames when status bar with FPS is visible
        if self.show_status_bar {
            window.request_animation_frame();
        }

        // Calculate FPS using the tracker
        let fps = self.fps_tracker.tick().round() as u32;

        let theme = Theme::global_mut(cx);
        let colors = theme.colors;
        let cursor = self.input_state.read(cx).cursor_position();
        let line = cursor.line.saturating_add(1);
        let column = cursor.character.saturating_add(1);
        // Character counts straight from the rope: total length and the
        // active selection (byte offsets converted to char offsets).
        let (char_count, selection_len) = {
            let state = self.input_state.read(cx);
            let text = state.text();
            let range = state.selected_range();
            let start = range.start.min(range.end).min(text.len());
            let end = range.start.max(range.end).min(text.len());
            (text.len_chars(), text.byte_to_char_idx(end) - text.byte_to_char_idx(start))
        };
        let char_count_display = Self::format_with_commas(char_count);

        // Show selection count if text is selected, otherwise show total char count
        let count_display = if selection_len > 0 {
            format!("{} of {} characters", Self::format_with_commas(selection_len), char_count_display)
        } else {
            format!("{} characters", char_count_display)
        };
        let show_status_bar = self.show_status_bar;
        let encoding = self.encoding.to_string();
        let line_ending = self.line_ending.to_string();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.background)
            .on_action(cx.listener(Self::export_pdf))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::paste))
            .children(self.goto_line_input.clone().map(|input| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.muted)
                    .text_color(colors.muted_foreground)
                    .text_sm()
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                        if ev.keystroke.key == "escape" {
                            this.close_goto_line(window, cx);
                        }
                    }))
                    .child("Go to line:")
                    .child(div().w(px(120.0)).child(Input::new(&input).small()))
            }))
            .child(
                // Main editor area
                div()
                    .flex_grow(1.0)
                    // xsmall sizing gives the editor no vertical padding of its
                    // own and 4px horizontal; the wrapper adds 4px on the left so
                    // the text sits 8px in, and nothing above or below, so the
                    // first line hugs the menu bar and the last hugs the status bar.
                    .pl_1()
                .child(
                    Editor::new(&self.input_state)
                        // No input chrome: the workspace supplies the background,
                        // so skip the component's own fill, radius and border.
                        .appearance(false)
                        .bordered(false)
                        .xsmall()
                        .h(relative(1.0))
                        .text_size(px(self.font_size))
                        // Plain text: the chosen family, not the code editor's monospace default.
                        .font_family(self.font_family.clone())
                        .line_height(relative(self.line_height))
                        .text_color(colors.accent_foreground)
                    )
            )
            .children(if show_status_bar {
                Some(
                    // Status bar
                    div()
                        .h(px(24.0))
                        .bg(colors.muted)
                        .border_t_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .px_2()
                        .text_color(colors.muted_foreground)
                        .child(format!("Ln {}, Col {}", line, column))
                        .child(Self::separator(colors.border))
                        .child(count_display)
                        .child(Self::separator(colors.border))
                        .child(
                            div()
                                .id("line-ending-toggle")
                                .cursor_pointer()
                                .px_1()
                                .rounded(px(3.0))
                                .hover(|s| s.bg(colors.accent))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_line_ending(window, cx);
                                }))
                                .child(line_ending),
                        )
                        .child(Self::separator(colors.border))
                        .child(encoding)
                        .child(Self::separator(colors.border))
                        .child(format!("{} FPS", fps)),
                )
            } else {
                None
            })
    }
}

impl TextEditor {
    fn separator(color: Hsla) -> impl IntoElement {
        div()
            .h(px(14.0))
            .w(px(1.0))
            .mx(px(4.0))
            .bg(color)
    }

    fn format_with_commas(value: usize) -> String {
        let s = value.to_string();
        let mut out = String::new();
        for (i, ch) in s.chars().rev().enumerate() {
            if i > 0 && i % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        out.chars().rev().collect()
    }
}

/// Normalize tabs to two spaces.
fn normalize_tabs(content: &str) -> String {
    content.replace('\t', "  ")
}

#[cfg(test)]
mod tests {
    use super::normalize_tabs;

    #[test]
    fn test_normalize_tabs() {
        assert_eq!(normalize_tabs("hello\tworld"), "hello  world");
        assert_eq!(normalize_tabs("\t\t"), "    ");
        assert_eq!(normalize_tabs("no tabs"), "no tabs");
    }
}

/// Regression test for the bug that made me vendor gpui-component 0.8:
/// the search panel re-selected its query after every keystroke, so typing
/// "abc" left the query as "c". If an upgrade brings it back, this fails.
#[cfg(test)]
mod search_regression {
    use super::TextEditor;
    use gpui::{AppContext as _, TestAppContext};
    use gpui_component::Root;

    #[gpui::test]
    fn typing_in_search_panel_keeps_every_character(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| TextEditor::new(window, cx, "abc xyz c\n".repeat(50)));
            Root::new(editor, window, cx)
        });
        let editor = editor.read_with(cx, |root, _| {
            root.view().clone().downcast::<TextEditor>().unwrap()
        });

        cx.update(|window, cx| editor.update(cx, |e, cx| e.open_search(window, cx)));
        cx.run_until_parked();
        cx.simulate_input("abc");
        cx.run_until_parked();

        let query = editor.read_with(cx, |e, cx| {
            e.input_state.read(cx).search_session().query.clone()
        });
        assert_eq!(query, "abc");
    }
}
