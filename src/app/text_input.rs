//! A text field: caret, selection by mouse and keys, the clipboard, IME input, masked passwords and
//! several lines. The field draws only its text; `field` frames it as a glass text box.

use std::ops::Range;

use gpui::{
    div, fill, point, prelude::*, px, relative, size, App, Bounds, ClipboardItem, Context, CursorStyle, Div,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, GlobalElementId, Hsla,
    KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Style, Subscription, TextRun, UTF16Selection, Window,
};

use crate::theme::Palette;

const MASK: char = '•';

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    /// The text changed by typing, pasting or cutting.
    Changed,
    /// Enter on a single line field.
    Submitted,
    /// The field lost the keyboard.
    Blurred,
}

pub struct TextInput {
    focus: FocusHandle,
    text: String,
    selected: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    placeholder: SharedString,
    masked: bool,
    multiline: bool,
    rows: usize,
    read_only: bool,
    max_chars: Option<usize>,
    accepts: Option<fn(char) -> bool>,
    selection_color: Hsla,
    selecting: bool,
    scroll_x: Pixels,
    layout: Option<Layout>,
    _blur: Subscription,
}

/// What was drawn last, for the mouse and the IME.
struct Layout {
    lines: Vec<ShapedLine>,
    starts: Vec<usize>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    scroll_x: Pixels,
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl TextInput {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |input, _, cx| {
            input.selecting = false;
            input.marked = None;
            cx.emit(TextInputEvent::Blurred);
            cx.notify();
        });
        Self {
            focus,
            text: String::new(),
            selected: 0..0,
            reversed: false,
            marked: None,
            placeholder: SharedString::default(),
            masked: false,
            multiline: false,
            rows: 1,
            read_only: false,
            max_chars: None,
            accepts: None,
            selection_color: super::glass::selection(),
            selecting: false,
            scroll_x: px(0.),
            layout: None,
            _blur: blur,
        }
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.set_text_quietly(text.into());
        self
    }

    pub fn with_placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Several lines, Enter starting a new one; at least `rows` tall.
    pub fn multiline(mut self, rows: usize) -> Self {
        self.multiline = true;
        self.rows = rows.max(1);
        self
    }

    pub fn max_chars(mut self, max: usize) -> Self {
        self.max_chars = Some(max);
        self
    }

    /// Only characters this lets through are typed or pasted.
    pub fn accepting(mut self, accepts: fn(char) -> bool) -> Self {
        self.accepts = Some(accepts);
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        self.read_only = read_only;
        cx.notify();
    }

    pub fn set_selection_color(&mut self, color: Hsla) {
        self.selection_color = color;
    }

    /// Replaces the text without telling anyone; the caret goes to its end.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.set_text_quietly(text.into());
        cx.notify();
    }

    fn set_text_quietly(&mut self, text: String) {
        self.text = text;
        self.selected = self.text.len()..self.text.len();
        self.reversed = false;
        self.marked = None;
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selected.start } else { self.selected.end }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected = offset..offset;
        self.reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.reversed {
            self.selected.start = offset;
        } else {
            self.selected.end = offset;
        }
        if self.selected.end < self.selected.start {
            self.reversed = !self.reversed;
            self.selected = self.selected.end..self.selected.start;
        }
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.text[..offset].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text[offset..].chars().next().map_or(self.text.len(), |c| offset + c.len_utf8())
    }

    fn previous_word(&self, offset: usize) -> usize {
        let before = &self.text[..offset];
        let trimmed = before.trim_end_matches(|c: char| !c.is_alphanumeric());
        trimmed.rfind(|c: char| !c.is_alphanumeric()).map_or(0, |i| i + trimmed[i..].chars().next().map_or(1, char::len_utf8))
    }

    fn next_word(&self, offset: usize) -> usize {
        let after = &self.text[offset..];
        let skipped = after.len() - after.trim_start_matches(|c: char| !c.is_alphanumeric()).len();
        let rest = &after[skipped..];
        offset + skipped + rest.find(|c: char| !c.is_alphanumeric()).unwrap_or(rest.len())
    }

    fn line_start(&self, offset: usize) -> usize {
        self.text[..offset].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, offset: usize) -> usize {
        self.text[offset..].find('\n').map_or(self.text.len(), |i| offset + i)
    }

    /// The same column on the line above (-1) or below (1), measured in characters.
    fn vertical(&self, offset: usize, direction: i32) -> usize {
        let start = self.line_start(offset);
        let column = self.text[start..offset].chars().count();
        let target = if direction < 0 {
            if start == 0 {
                return 0;
            }
            self.line_start(start - 1)
        } else {
            let end = self.line_end(offset);
            if end == self.text.len() {
                return self.text.len();
            }
            end + 1
        };
        let end = self.line_end(target);
        self.text[target..end].char_indices().nth(column).map_or(end, |(i, _)| target + i)
    }

    /// Keeps what may be typed: no control characters, one line unless several are wanted, the length.
    fn clean(&self, typed: &str, replacing: usize) -> String {
        let typed = typed.replace("\r\n", "\n").replace('\r', "\n");
        let mut out: String = typed
            .chars()
            .map(|c| if c == '\n' && !self.multiline { ' ' } else { c })
            .filter(|c| *c == '\n' || !c.is_control())
            .filter(|c| *c == '\n' || self.accepts.is_none_or(|accepts| accepts(*c)))
            .collect();
        if let Some(max) = self.max_chars {
            let room = max.saturating_sub(self.text.chars().count().saturating_sub(replacing));
            if let Some((cut, _)) = out.char_indices().nth(room) {
                out.truncate(cut);
            }
        }
        out
    }

    fn replace(&mut self, range: Range<usize>, typed: &str, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let replacing = self.text[range.clone()].chars().count();
        let typed = self.clean(typed, replacing);
        if typed.is_empty() && range.is_empty() {
            return;
        }
        self.text.replace_range(range.clone(), &typed);
        let caret = range.start + typed.len();
        self.selected = caret..caret;
        self.reversed = false;
        self.marked = None;
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn delete_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            let caret = self.cursor();
            let range = if offset < caret { offset..caret } else { caret..offset };
            self.replace(range, "", cx);
        } else {
            self.replace(self.selected.clone(), "", cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let caret = self.cursor();
        let shift = m.shift;
        let word = m.control;
        let target = match keystroke.key.as_str() {
            "left" if !self.selected.is_empty() && !shift => Some(self.selected.start),
            "right" if !self.selected.is_empty() && !shift => Some(self.selected.end),
            "left" => Some(if word { self.previous_word(caret) } else { self.previous_boundary(caret) }),
            "right" => Some(if word { self.next_word(caret) } else { self.next_boundary(caret) }),
            "home" => Some(if word || !self.multiline { 0 } else { self.line_start(caret) }),
            "end" => Some(if word || !self.multiline { self.text.len() } else { self.line_end(caret) }),
            "up" if self.multiline => Some(self.vertical(caret, -1)),
            "down" if self.multiline => Some(self.vertical(caret, 1)),
            _ => None,
        };
        if let Some(target) = target {
            if shift {
                self.select_to(target, cx);
            } else {
                self.move_to(target, cx);
            }
            cx.stop_propagation();
            return;
        }
        match keystroke.key.as_str() {
            "backspace" => {
                let to = if word { self.previous_word(caret) } else { self.previous_boundary(caret) };
                self.delete_to(to, cx);
            }
            "delete" => {
                let to = if word { self.next_word(caret) } else { self.next_boundary(caret) };
                self.delete_to(to, cx);
            }
            "enter" if self.multiline && !m.control => self.replace(self.selected.clone(), "\n", cx),
            "enter" => {
                cx.emit(TextInputEvent::Submitted);
            }
            "a" if m.control => self.select_all(cx),
            "c" | "insert" if m.control => self.copy(cx),
            "x" if m.control => {
                self.copy(cx);
                if !self.masked {
                    self.replace(self.selected.clone(), "", cx);
                }
            }
            "v" if m.control => self.paste(cx),
            "insert" if shift => self.paste(cx),
            _ => return,
        }
        let _ = window;
        cx.stop_propagation();
    }

    fn copy(&self, cx: &mut Context<Self>) {
        // A password is never put on the clipboard.
        if !self.selected.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.selected.clone()].to_owned()));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace(self.selected.clone(), &text, cx);
        }
    }

    fn index_for_point(&self, position: Point<Pixels>) -> usize {
        let Some(layout) = &self.layout else { return self.text.len() };
        let y = position.y - layout.bounds.top();
        let row = if y < px(0.) { 0 } else { ((y / layout.line_height) as usize).min(layout.lines.len().saturating_sub(1)) };
        let Some(line) = layout.lines.get(row) else { return self.text.len() };
        let x = position.x - layout.bounds.left() + layout.scroll_x;
        let shown = line.closest_index_for_x(x);
        layout.starts[row] + self.offset_from_shown(layout.starts[row], shown)
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let at = self.index_for_point(event.position);
        if event.click_count >= 2 && !self.masked {
            let start = self.previous_word(self.next_boundary(at).min(self.text.len()));
            let end = self.next_word(start);
            self.selected = start.min(end)..end.max(start);
            self.reversed = false;
            cx.notify();
            return;
        }
        self.selecting = true;
        if event.modifiers.shift {
            self.select_to(at, cx);
        } else {
            self.move_to(at, cx);
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let at = self.index_for_point(event.position);
            self.select_to(at, cx);
        }
    }

    /// What is drawn for one line: the text, or the mask for a password.
    fn shown(&self, line: &str) -> String {
        if self.masked { line.chars().map(|_| MASK).collect() } else { line.to_owned() }
    }

    /// An offset into a line as drawn, from one into the text.
    fn to_shown(&self, line_start: usize, offset: usize) -> usize {
        if self.masked { self.text[line_start..offset].chars().count() * MASK.len_utf8() } else { offset - line_start }
    }

    fn offset_from_shown(&self, line_start: usize, shown: usize) -> usize {
        if !self.masked {
            return shown;
        }
        let chars = shown / MASK.len_utf8();
        self.text[line_start..].char_indices().nth(chars).map_or(self.text.len() - line_start, |(i, _)| i)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..offset.min(self.text.len())].chars().map(char::len_utf16).sum()
    }

    fn offset_from_utf16(&self, utf16: usize) -> usize {
        let mut count = 0;
        for (i, c) in self.text.char_indices() {
            if count >= utf16 {
                return i;
            }
            count += c.len_utf16();
        }
        self.text.len()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range);
        adjusted.replace(self.range_to_utf16(&range));
        Some(self.text[range].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or(self.marked.clone())
            .unwrap_or(self.selected.clone());
        self.replace(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let range = range
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or(self.marked.clone())
            .unwrap_or(self.selected.clone());
        self.text.replace_range(range.clone(), text);
        self.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
        self.selected = selected
            .as_ref()
            .map(|inner| {
                let inner = self.range_from_utf16(inner);
                range.start + inner.start..range.start + inner.end
            })
            .unwrap_or_else(|| range.start + text.len()..range.start + text.len());
        self.reversed = false;
        cx.emit(TextInputEvent::Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = self.range_from_utf16(&range);
        let row = layout.starts.iter().rposition(|start| *start <= range.start)?;
        let line = layout.lines.get(row)?;
        let start = layout.starts[row];
        let left = line.x_for_index(self.to_shown(start, range.start)) - layout.scroll_x;
        let right = line.x_for_index(self.to_shown(start, range.end.min(self.line_end(range.start)))) - layout.scroll_x;
        let top = layout.bounds.top() + layout.line_height * row as f32;
        Some(Bounds::from_corners(
            point(layout.bounds.left() + left, top),
            point(layout.bounds.left() + right, top + layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.offset_to_utf16(self.index_for_point(position)))
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(("text-input", cx.entity_id().as_u64() as usize))
            .key_context("TextInput")
            .track_focus(&self.focus)
            .w_full()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(|input, _, _, _| input.selecting = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|input, _, _, _| input.selecting = false))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .child(TextElement { input: cx.entity() })
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct Prepainted {
    lines: Vec<ShapedLine>,
    starts: Vec<usize>,
    placeholder: Option<ShapedLine>,
    selections: Vec<PaintQuad>,
    caret: Option<PaintQuad>,
    line_height: Pixels,
    scroll_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let input = self.input.read(cx);
        let rows = if input.multiline { input.text.split('\n').count().max(input.rows) } else { 1 };
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = (window.line_height() * rows as f32).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepainted {
        let input = self.input.read(cx);
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let run = |len: usize, color: Hsla| TextRun {
            len,
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut starts = Vec::new();
        let mut lines = Vec::new();
        let mut at = 0;
        for line in input.text.split('\n') {
            starts.push(at);
            let shown = input.shown(line);
            let mut runs = vec![run(shown.len(), style.color)];
            // The IME's text, underlined while it is being composed.
            if let Some(marked) = input.marked.clone().filter(|m| m.start >= at && m.end <= at + line.len()) {
                let (from, to) = (input.to_shown(at, marked.start), input.to_shown(at, marked.end));
                let underline = gpui::UnderlineStyle { color: Some(style.color), thickness: px(1.), wavy: false };
                runs = [run(from, style.color), TextRun { underline: Some(underline), ..run(to - from, style.color) }, run(shown.len() - to, style.color)]
                    .into_iter()
                    .filter(|r| r.len > 0)
                    .collect();
            }
            lines.push(window.text_system().shape_line(shown.into(), font_size, &runs, None));
            at += line.len() + 1;
        }
        let placeholder = (input.text.is_empty() && !input.placeholder.is_empty()).then(|| {
            let mut color = style.color;
            color.a *= 0.55;
            // Only the first line of a hint is drawn.
            let first: SharedString = input.placeholder.split('\n').next().unwrap_or_default().to_owned().into();
            window.text_system().shape_line(first.clone(), font_size, &[run(first.len(), color)], None)
        });

        let caret = input.cursor();
        let row_of = |offset: usize| starts.iter().rposition(|s| *s <= offset).unwrap_or(0);
        let caret_row = row_of(caret);
        let caret_x = lines[caret_row].x_for_index(input.to_shown(starts[caret_row], caret));
        let width = bounds.size.width;
        let mut scroll_x = input.scroll_x;
        if caret_x - scroll_x > width - px(2.) {
            scroll_x = caret_x - width + px(2.);
        }
        if caret_x < scroll_x {
            scroll_x = caret_x;
        }
        let widest = lines.iter().map(|l| l.width).fold(px(0.), |a, b| if b > a { b } else { a });
        if widest - scroll_x < width - px(2.) {
            scroll_x = (widest - width + px(2.)).max(px(0.));
        }

        let mut selections = Vec::new();
        if !input.selected.is_empty() {
            let (first, last) = (row_of(input.selected.start), row_of(input.selected.end));
            for row in first..=last {
                let start = starts[row];
                let end = start + input.text[start..].find('\n').unwrap_or(input.text.len() - start);
                let from = input.selected.start.max(start);
                let to = input.selected.end.min(end);
                let left = lines[row].x_for_index(input.to_shown(start, from)) - scroll_x;
                let mut right = lines[row].x_for_index(input.to_shown(start, to)) - scroll_x;
                if row < last {
                    right += px(4.);
                }
                let top = bounds.top() + line_height * row as f32;
                selections.push(fill(
                    Bounds::from_corners(point(bounds.left() + left, top), point(bounds.left() + right, top + line_height)),
                    input.selection_color,
                ));
            }
        }
        let focused = input.focus.is_focused(window);
        let caret = (focused && input.selected.is_empty()).then(|| {
            fill(
                Bounds::new(
                    point(bounds.left() + caret_x - scroll_x, bounds.top() + line_height * caret_row as f32 + px(2.)),
                    size(px(1.5), line_height - px(4.)),
                ),
                // The caret in the accent, as the selection.
                input.selection_color.opacity(1.),
            )
        });
        Prepainted { lines, starts, placeholder, selections, caret, line_height, scroll_x }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepainted: &mut Prepainted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus.clone();
        if focus.is_focused(window) {
            window.handle_input(&focus, ElementInputHandler::new(bounds, self.input.clone()), cx);
        }
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in prepainted.selections.drain(..) {
                window.paint_quad(quad);
            }
            let left = bounds.left() - prepainted.scroll_x;
            if let Some(placeholder) = &prepainted.placeholder {
                let _ = placeholder.paint(point(bounds.left(), bounds.top()), prepainted.line_height, window, cx);
            }
            for (row, line) in prepainted.lines.iter().enumerate() {
                let origin = point(left, bounds.top() + prepainted.line_height * row as f32);
                let _ = line.paint(origin, prepainted.line_height, window, cx);
            }
            if let Some(caret) = prepainted.caret.take() {
                window.paint_quad(caret);
            }
        });
        let lines = std::mem::take(&mut prepainted.lines);
        let starts = std::mem::take(&mut prepainted.starts);
        let (line_height, scroll_x) = (prepainted.line_height, prepainted.scroll_x);
        self.input.update(cx, |input, _| {
            input.scroll_x = scroll_x;
            input.layout = Some(Layout { lines, starts, bounds, line_height, scroll_x });
        });
    }
}

/// The field: the control fill with a hairline, brighter with a sky edge and a faint glow while it has the
/// keyboard.
pub fn field(input: &Entity<TextInput>, palette: &Palette, window: &Window, cx: &App) -> Div {
    let focused = input.read(cx).is_focused(window);
    super::ui::field_frame(focused, palette)
        .relative()
        .py(px(5.))
        .overflow_hidden()
        .when(focused, |s| s.shadow(super::glass::glow(palette.sky.opacity(0.2), 8.)))
        .child(input.clone())
}

/// Digits only, for number fields.
pub fn digits(c: char) -> bool {
    c.is_ascii_digit()
}

/// A signed number.
pub fn signed_digits(c: char) -> bool {
    c.is_ascii_digit() || c == '-'
}
