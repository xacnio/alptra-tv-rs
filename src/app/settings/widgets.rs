//! Building blocks of the settings pages: header, row groups on navy glass under sky labels, buttons, switches,
//! drop-downs, number boxes, notices, progress and the page dialog.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    canvas, div, prelude::*, px, Animation, AnimationExt, AnyElement, App, Bounds, Context, Div, ElementId, Entity,
    FontWeight, Hsla, MouseButton, Pixels, SharedString, Stateful, Window,
};

use super::{Dialog, Popup, SettingsView};
use crate::app::glass;
use crate::app::text_input::{self, TextInput, TextInputEvent};
use crate::app::ui::{self, icon, tip, ButtonKind, IconSource};
use crate::theme::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogButton {
    Primary,
    Secondary,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Informational,
    Success,
    Warning,
    Error,
}

/// A drop-down entry: its text, a second line, and its font.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComboItem {
    pub text: String,
    pub detail: Option<String>,
    pub font: Option<SharedString>,
}

impl ComboItem {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), detail: None, font: None }
    }
}

impl From<String> for ComboItem {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for ComboItem {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

type NumberHandler = Rc<dyn Fn(&mut SettingsView, i64, &mut Window, &mut Context<SettingsView>)>;
type Act = Box<dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)>;

// --- colours ---

/// Control background at rest and on hover.
pub fn control_fill(palette: &Palette) -> Hsla {
    glass::control(palette)
}

pub fn control_hover(palette: &Palette) -> Hsla {
    glass::control_hover(palette)
}

/// Links and accented words.
pub fn accent_text(palette: &Palette) -> Hsla {
    palette.focus
}

/// A notice's background, colour and icon.
pub fn severity_colors(severity: Severity, palette: &Palette) -> (Hsla, Hsla, &'static str) {
    let (colour, name) = match severity {
        Severity::Informational => (palette.focus, "info"),
        Severity::Success => (ui::success(palette), "circle-check"),
        Severity::Warning => (ui::caution(palette), "warning"),
        Severity::Error => (ui::critical(palette), "circle-alert"),
    };
    (colour.opacity(if palette.dark { 0.1 } else { 0.08 }), colour, name)
}

// --- text ---

/// Page header: large bold name, a dim description, and a hairline below.
pub fn page_header(title: impl Into<SharedString>, description: Option<String>, palette: &Palette) -> Div {
    div()
        .mb(px(6.))
        .pb(px(16.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .border_b_1()
        .border_color(glass::hairline(palette))
        .child(div().text_size(px(24.)).line_height(px(30.)).font_weight(FontWeight::EXTRA_BOLD).child(title.into()))
        .when_some(description, |s, text| {
            s.child(div().text_size(px(13.)).line_height(px(19.)).text_color(palette.text_secondary).child(text))
        })
}

/// The small sky label over a group of rows.
pub fn heading(text: impl Into<SharedString>, palette: &Palette) -> Div {
    group_label(text.into(), palette).mt(px(20.))
}

fn group_label(text: SharedString, palette: &Palette) -> Div {
    ui::group_label(text, palette).mb(px(8.)).px(px(2.))
}

/// A larger title with a line under it, as the support and lock sections have.
pub fn section_title(title: impl Into<SharedString>, description: impl Into<SharedString>, palette: &Palette) -> Div {
    div()
        .mt(px(14.))
        .mb(px(6.))
        .px(px(2.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(div().text_size(px(16.)).font_weight(FontWeight::BOLD).child(title.into()))
        .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(palette.text_secondary).child(description.into()))
}

/// A small secondary line.
pub fn note(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div().mb(px(8.)).px(px(2.)).text_size(px(12.5)).line_height(px(18.)).text_color(palette.text_secondary).child(text.into())
}

/// A line in the secondary colour, the size of a description.
pub fn line(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div().text_size(px(12.5)).line_height(px(18.)).text_color(palette.text_secondary).child(text.into())
}

/// A row's title with its description under it.
pub fn label(title: impl Into<SharedString>, description: impl Into<SharedString>, palette: &Palette) -> Div {
    let description = description.into();
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(palette.text).child(title.into()))
        .when(!description.is_empty(), |s| s.child(line(description, palette)))
}

/// Tabular figures in bright text, for live values.
pub fn figure(text: impl Into<SharedString>, palette: &Palette) -> Div {
    ui::tabular(div()).text_size(px(13.)).font_weight(FontWeight::BOLD).text_color(palette.text).child(text.into())
}

// --- panels ---

/// Navy glass with a hairline border: the base for rows and blocks.
pub fn panel(palette: &Palette) -> Div {
    ui::panel(palette)
}

/// A choice as a tile: quiet at rest, blue tint with a sky border when selected.
pub fn tile(id: impl Into<ElementId>, chosen: bool, palette: &Palette) -> Stateful<Div> {
    let hover = glass::pane_hover(palette);
    div()
        .id(id)
        .rounded(px(ui::RADIUS_PANEL))
        .border_1()
        .cursor_pointer()
        .when(chosen, |s| s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette)))
        .when(!chosen, |s| s.bg(glass::control(palette)).border_color(glass::hairline(palette)).hover(move |s| s.bg(hover)))
}

/// An empty panel, padded as a row is.
pub fn card(palette: &Palette) -> Div {
    panel(palette).mb(px(10.)).px(px(18.)).py(px(14.)).flex().flex_col()
}

/// A row on a panel of its own: the label filling the left, the editor at the right.
pub fn row(label: impl IntoElement, side: impl IntoElement, palette: &Palette) -> Div {
    panel(palette).mb(px(8.)).px(px(18.)).child(item(label, side))
}

/// A row inside a group: the label filling the left, the editor at the right.
pub fn item(label: impl IntoElement, side: impl IntoElement) -> Div {
    div()
        .py(px(12.))
        .min_h(px(56.))
        .flex()
        .items_center()
        .gap(px(20.))
        .child(div().flex_1().min_w_0().child(label))
        .child(div().flex_none().flex().items_center().gap(px(8.)).child(side))
}

/// Rows on one glass panel under a small sky label, split by hairlines; nothing when there are no rows.
pub fn group(title: Option<SharedString>, trailing: Option<AnyElement>, rows: Vec<AnyElement>, palette: &Palette) -> AnyElement {
    if rows.is_empty() && title.is_none() {
        return div().into_any_element();
    }
    let separator = glass::hairline(palette);
    let label = (title.is_some() || trailing.is_some()).then(|| {
        div()
            .flex()
            .items_end()
            .justify_between()
            .gap(px(12.))
            .children(title.map(|title| group_label(title, palette)))
            .children(trailing.map(|trailing| div().mb(px(6.)).child(trailing)))
    });
    div()
        .mt(px(14.))
        .children(label)
        .when(!rows.is_empty(), |s| {
            s.child(panel(palette).px(px(18.)).children(rows.into_iter().enumerate().map(move |(index, row)| {
                div().when(index > 0, |s| s.border_t_1().border_color(separator)).child(row)
            })))
        })
        .into_any_element()
}

/// A row for a group, taking the same arguments as `row`.
pub fn entry(label: impl IntoElement, side: impl IntoElement, _: &Palette) -> Div {
    item(label, side)
}

/// A group row: built, or a placeholder of its last height while far out of view.
enum GroupRow {
    Built(AnyElement),
    Room(Pixels),
}

/// Groups a page's elements: rows go on the open panel, a heading starts the next, anything else closes it
/// and stands alone.
pub struct Cards<'a> {
    palette: &'a Palette,
    out: Vec<AnyElement>,
    title: Option<SharedString>,
    rows: Vec<GroupRow>,
    open: bool,
    /// Whether a real row is on the open panel yet, after any introductory lines.
    has_rows: bool,
    /// Where the open group records row positions, and the page they scroll in.
    measured: Option<(ui::RowPlaces, gpui::ScrollHandle)>,
}

impl<'a> Cards<'a> {
    pub fn new(palette: &'a Palette) -> Self {
        Self { palette, out: Vec::new(), title: None, rows: Vec::new(), open: false, has_rows: false, measured: None }
    }

    /// Starts a group under a label.
    pub fn heading(&mut self, title: impl Into<SharedString>) {
        self.close();
        self.title = Some(title.into());
        self.open = true;
    }

    /// A row on the open panel, or on a new one without a label.
    pub fn row(&mut self, row: impl IntoElement) {
        self.open = true;
        self.has_rows = true;
        self.rows.push(GroupRow::Built(row.into_any_element()));
    }

    /// The open group (or the next one a row starts) records its row positions in `page`, so long lists build
    /// only rows near the view; [`Cards::row_far`] says which may be placeholders.
    pub fn measure(&mut self, places: &ui::RowPlaces, page: &gpui::ScrollHandle) {
        self.measured = Some((places.clone(), page.clone()));
    }

    /// For a measured group: makes the next row a placeholder when far out of view and returns true; otherwise
    /// the caller builds it.
    pub fn row_far(&mut self) -> bool {
        let Some((places, page)) = &self.measured else { return false };
        let Some(height) = places.far(page, self.rows.len()) else { return false };
        self.open = true;
        self.has_rows = true;
        self.rows.push(GroupRow::Room(height));
        true
    }

    /// A standalone element between groups; right after a heading it opens the panel instead.
    pub fn push(&mut self, element: impl IntoElement) {
        if self.open && !self.has_rows && self.title.is_some() {
            self.rows.push(GroupRow::Built(div().pt(px(12.)).pb(px(4.)).child(element).into_any_element()));
            return;
        }
        self.close();
        self.out.push(element.into_any_element());
    }

    pub fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.close();
        self.out.extend(elements);
    }

    /// Ends the open group, so the next row starts another.
    pub fn close(&mut self) {
        if self.open {
            let rows = std::mem::take(&mut self.rows);
            let measured = self.measured.take();
            self.out.push(match measured {
                Some((places, page)) => measured_group(self.title.take(), rows, &places, &page, self.palette),
                None => {
                    let rows = rows
                        .into_iter()
                        .map(|row| match row {
                            GroupRow::Built(row) => row,
                            GroupRow::Room(height) => div().h(height).into_any_element(),
                        })
                        .collect();
                    group(self.title.take(), None, rows, self.palette)
                }
            });
            self.open = false;
            self.has_rows = false;
        }
    }

    pub fn finish(mut self) -> Vec<AnyElement> {
        self.close();
        self.out
    }
}

/// [`group`] with row positions recorded during layout; a placeholder row takes the space its separator and
/// all had.
fn measured_group(
    title: Option<SharedString>,
    rows: Vec<GroupRow>,
    places: &ui::RowPlaces,
    page: &gpui::ScrollHandle,
    palette: &Palette,
) -> AnyElement {
    if rows.is_empty() && title.is_none() {
        return div().into_any_element();
    }
    let separator = glass::hairline(palette);
    div()
        .mt(px(14.))
        .children(title.map(|title| div().flex().items_end().justify_between().gap(px(12.)).child(group_label(title, palette))))
        .when(!rows.is_empty(), |s| {
            s.child(panel(palette).px(px(18.)).on_children_prepainted(places.recorder(page)).children(
                rows.into_iter().enumerate().map(move |(index, row)| match row {
                    GroupRow::Built(row) => div().when(index > 0, |s| s.border_t_1().border_color(separator)).child(row).into_any_element(),
                    GroupRow::Room(height) => div().h(height).into_any_element(),
                }),
            ))
        })
        .into_any_element()
}

// --- buttons ---

/// A kit button that acts when enabled and is dimmed otherwise.
fn kit_button(
    id: impl Into<ElementId>,
    text: SharedString,
    kind: ButtonKind,
    enabled: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let shown = if enabled { kind } else { ButtonKind::Secondary };
    let element = ui::button(id, text, shown, None, palette);
    if enabled { element } else { element.opacity(ui::DISABLED).cursor_default() }
}

fn clicks(
    element: Stateful<Div>,
    enabled: bool,
    cx: &mut Context<SettingsView>,
    on_click: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let mut element = element;
    let id = element.interactivity().element_id.as_ref().map(ToString::to_string);
    let element = match id {
        Some(id) => element.relative().child(super::walk::probe(id, super::walk::Kind::Press)),
        None => element,
    };
    element.on_click(cx.listener(move |view, _, window, cx| {
        cx.stop_propagation();
        on_click(view, window, cx);
    }))
}

/// A standard button with words.
pub fn button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_click: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    clicks(kit_button(id, text.into(), ButtonKind::Secondary, enabled, palette), enabled, cx, on_click)
}

/// The accent button: the one thing a page or dialog is for.
pub fn accent_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_click: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    clicks(kit_button(id, text.into(), ButtonKind::Primary, enabled, palette), enabled, cx, on_click)
}

/// A framed icon-only button with a tooltip.
pub fn icon_button(
    id: impl Into<ElementId>,
    name: impl IconSource,
    tooltip: &str,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_click: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    let (hover, over) = (glass::pane_hover(palette), palette.text);
    let element = div()
        .id(id)
        .flex_none()
        .size(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(ui::RADIUS_CONTROL))
        .bg(glass::control(palette))
        .border_1()
        .border_color(glass::hairline(palette))
        .text_color(if enabled { palette.text_secondary } else { palette.text_tertiary })
        .when(enabled, move |s| s.cursor_pointer().hover(move |s| s.bg(hover).text_color(over)))
        .child(icon(name, 15.))
        .tooltip(tip(tooltip.to_owned(), *palette));
    clicks(element, enabled, cx, on_click)
}

/// Accent-coloured text that acts when clicked.
pub fn hyperlink(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_click: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    let element = div()
        .id(id)
        .flex_none()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(accent_text(palette))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(text.into());
    clicks(element, true, cx, on_click)
}

/// Opens an address in the browser.
pub fn open_url(url: &str) {
    open_with_shell(url, None);
}

/// Shows a file selected in Explorer, or a folder opened.
#[cfg(windows)]
pub fn show_in_folder(path: &std::path::Path, folder: bool) {
    let arguments = if folder || !path.is_file() {
        let shown = if folder { path.to_path_buf() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or_default() };
        format!("\"{}\"", shown.display())
    } else {
        format!("/select,\"{}\"", path.display())
    };
    open_with_shell("explorer.exe", Some(&arguments));
}

/// Opens the folder, or the one holding the file.
#[cfg(not(windows))]
pub fn show_in_folder(path: &std::path::Path, folder: bool) {
    let shown = if folder || !path.is_file() { path.to_path_buf() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or_default() };
    open_with_shell(&shown.to_string_lossy(), None);
}

#[cfg(windows)]
fn open_with_shell(file: &str, arguments: Option<&str>) {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new(if arguments.is_some() { file } else { "explorer.exe" });
    match arguments {
        Some(arguments) => {
            command.raw_arg(arguments);
        }
        None => {
            command.arg(file);
        }
    }
    if let Err(e) = command.spawn() {
        log::warn!("could not open {file}: {e}");
    }
}

/// Hands a URL or path to the desktop's opener.
#[cfg(not(windows))]
fn open_with_shell(file: &str, _arguments: Option<&str>) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    match std::process::Command::new(opener).arg(file).spawn() {
        // Reaped so it leaves no zombie.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => log::warn!("could not open {file}: {e}"),
    }
}

// --- switches ---

/// The switch alone.
pub fn switch(on: bool, enabled: bool, palette: &Palette) -> Div {
    ui::switch_mark(on, palette).when(!enabled, |s| s.opacity(ui::DISABLED))
}

/// A switch that toggles the value when clicked.
pub fn toggle(
    id: impl Into<ElementId>,
    on: bool,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_change: impl Fn(&mut SettingsView, bool, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    let element = div().id(id).flex().items_center().when(enabled, |s| s.cursor_pointer()).child(switch(on, enabled, palette));
    clicks(element, enabled, cx, move |view, window, cx| on_change(view, !on, window, cx))
}

/// A checkbox with a label.
pub fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    text: impl Into<SharedString>,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_change: impl Fn(&mut SettingsView, bool, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Stateful<Div> {
    let text = text.into();
    let element = div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(10.))
        .min_h(px(32.))
        .when(enabled, |s| s.cursor_pointer())
        .when(!enabled, |s| s.text_color(palette.text_tertiary))
        .child(ui::tick_box(checked, false, palette))
        .when(!text.is_empty(), |s| s.child(div().text_size(px(14.)).child(text)));
    clicks(element, enabled, cx, move |view, window, cx| on_change(view, !checked, window, cx))
}

// --- drop-downs ---

/// An element recording where its parent was drawn, for a drop-down or slider to read.
pub fn track_bounds(view: &SettingsView, id: impl Into<SharedString>) -> impl IntoElement {
    let id = id.into();
    let bounds = view.bounds.clone();
    canvas(
        move |area: Bounds<Pixels>, _, _| {
            bounds.borrow_mut().insert(id.clone(), area);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A choice from a list: the selected entry, opening the list over the page when clicked.
#[allow(clippy::too_many_arguments)]
pub fn combo(
    view: &SettingsView,
    id: impl Into<SharedString>,
    items: Vec<ComboItem>,
    selected: Option<usize>,
    width: f32,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    on_choose: impl Fn(&mut SettingsView, usize, &mut Window, &mut Context<SettingsView>) + 'static,
) -> AnyElement {
    let id: SharedString = id.into();
    let shown = selected.and_then(|i| items.get(i)).cloned().unwrap_or_default();
    let open = view.popup.as_ref().is_some_and(|p| p.id == id);
    let choose: super::ChooseHandler = Rc::new(on_choose);
    let hover = control_hover(palette);
    let key = id.clone();
    ui::field_frame(open, palette)
        .id(ElementId::Name(id.clone()))
        .relative()
        .w(px(width))
        .flex_none()
        .py(px(5.))
        .when(enabled, |s| s.cursor_pointer().hover(move |s| s.bg(hover)))
        .when(!enabled, |s| s.text_color(palette.text_tertiary))
        .child(track_bounds(view, id.clone()))
        .when(enabled, |s| s.child(super::walk::probe(id.clone(), super::walk::Kind::Press)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when_some(shown.font.clone(), |s, font| s.font_family(font))
                .child(shown.text),
        )
        .child(icon(if open { "chevron-up" } else { "chevron-down" }, 13.).text_color(palette.text_secondary))
        .when(enabled, |s| {
            s.on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                cx.stop_propagation();
                if view.popup.as_ref().is_some_and(|p| p.id == key) {
                    view.popup = None;
                    cx.notify();
                    return;
                }
                let area = view.bounds.borrow().get(&key).copied();
                let at = match area {
                    Some(area) => gpui::point(area.left(), area.bottom() + px(4.)),
                    None => event.position(),
                };
                view.popup = Some(Popup {
                    id: key.clone(),
                    at,
                    width: area.map_or(width, |b| f32::from(b.size.width)),
                    items: items.clone(),
                    selected,
                    choose: choose.clone(),
                    scroll: gpui::ScrollHandle::new(),
                });
                cx.notify();
            }))
        })
        .into_any_element()
}

/// The open list of a drop-down.
pub fn combo_list(popup: &Popup, max_height: Pixels, palette: &Palette, cx: &mut Context<SettingsView>) -> AnyElement {
    let hover = glass::sheet_hover(palette);
    let mut list = ui::scroll_column("settings-popup-list", &popup.scroll).flex_initial().gap(px(1.));
    let sheet = div()
        .relative()
        .w(px(popup.width.max(140.)))
        .max_h(max_height)
        .p(px(5.))
        .rounded(px(ui::RADIUS_MENU))
        .bg(glass::sheet(palette))
        .border_1()
        .border_color(glass::edge_strong(palette))
        .shadow_xl()
        .font_family(crate::app::FONT)
        .text_size(px(13.5))
        .text_color(palette.text)
        .flex()
        .flex_col();
    for (index, item) in popup.items.iter().enumerate() {
        let chosen = popup.selected == Some(index);
        let choose = popup.choose.clone();
        list = list.child(
            div()
                .id(("settings-popup-item", index))
                .relative()
                .px(px(10.))
                .py(px(5.))
                .min_h(px(30.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(ui::RADIUS_CHIP))
                .cursor_pointer()
                .when(chosen, |s| s.bg(glass::lit(palette)))
                .when(!chosen, |s| s.hover(move |s| s.bg(hover)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .when(item.detail.is_some(), |s| s.font_weight(FontWeight::SEMIBOLD))
                                .when_some(item.font.clone(), |s, font| s.font_family(font).text_size(px(15.)))
                                .child(item.text.clone()),
                        )
                        .when_some(item.detail.clone(), |s, detail| {
                            s.child(div().text_size(px(12.)).text_color(palette.text_secondary).child(detail))
                        }),
                )
                .child(div().w(px(14.)).flex_none().when(chosen, |s| s.child(icon("check", 14.).text_color(palette.sky))))
                .child(super::walk::probe(format!("settings-popup-item-{index}"), super::walk::Kind::Press))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.popup = None;
                    choose(view, index, window, cx);
                    cx.notify();
                })),
        );
    }
    sheet
        .child(list)
        .child(ui::scrollbar("settings-popup-bar", &popup.scroll, palette).absolute().top(px(5.)).bottom(px(5.)).right(px(0.)))
        .into_any_element()
}

// --- numbers and words ---

/// A text field in the glass style.
pub fn field(input: &Entity<TextInput>, palette: &Palette, window: &Window, cx: &App) -> Div {
    text_input::field(input, palette, window, cx)
}

impl SettingsView {
    /// A framed text field made on first use.
    #[allow(clippy::too_many_arguments)]
    pub fn text_box(
        &mut self,
        id: impl Into<SharedString>,
        width: f32,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
        make: impl FnOnce(TextInput) -> TextInput,
        handle: impl Fn(&mut SettingsView, &Entity<TextInput>, &TextInputEvent, &mut Window, &mut Context<SettingsView>)
            + 'static,
    ) -> Div {
        let id: SharedString = id.into();
        let input = self.input(id.clone(), window, cx, make, handle);
        field(&input, palette, window, cx)
            .w(px(width))
            .child(super::walk::probe(id, super::walk::Kind::Text(input.clone())))
    }

    /// An integer in a box with step buttons: committed on Enter, on blur and on every step; clamped to its range.
    #[allow(clippy::too_many_arguments)]
    pub fn number_box(
        &mut self,
        id: impl Into<SharedString>,
        value: i64,
        minimum: i64,
        maximum: i64,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_commit: impl Fn(&mut SettingsView, i64, &mut Window, &mut Context<SettingsView>) + 'static,
    ) -> Div {
        let id: SharedString = id.into();
        let on_commit: NumberHandler = Rc::new(on_commit);
        let commit = on_commit.clone();
        let accepts = if minimum < 0 { text_input::signed_digits } else { text_input::digits };
        let input = self.input(
            id.clone(),
            window,
            cx,
            |input| input.with_text(value.to_string()).accepting(accepts).max_chars(12),
            move |view, entity, event, window, cx| {
                if matches!(event, TextInputEvent::Blurred | TextInputEvent::Submitted) {
                    let typed = entity.read(cx).text().trim().to_owned();
                    // Emptied, the box reverts: an empty number is never saved.
                    let Ok(number) = typed.parse::<i64>() else {
                        entity.update(cx, |input, cx| input.set_text(value.to_string(), cx));
                        return;
                    };
                    let number = number.clamp(minimum, maximum);
                    if number.to_string() != typed {
                        entity.update(cx, |input, cx| input.set_text(number.to_string(), cx));
                    }
                    commit(view, number, window, cx);
                }
            },
        );
        let step = |delta: i64, input: Entity<TextInput>, on_commit: NumberHandler| {
            move |view: &mut SettingsView, window: &mut Window, cx: &mut Context<SettingsView>| {
                let current = input.read(cx).text().trim().parse::<i64>().unwrap_or(value);
                let next = (current + delta).clamp(minimum, maximum);
                input.update(cx, |input, cx| input.set_text(next.to_string(), cx));
                on_commit(view, next, window, cx);
            }
        };
        let up = step(1, input.clone(), on_commit.clone());
        let down = step(-1, input.clone(), on_commit);
        let (hover, sky) = (control_hover(palette), palette.sky);
        let spin = |id: SharedString, name: &'static str, cx: &mut Context<Self>, act: Act| {
            div()
                .id(ElementId::Name(id))
                .w(px(24.))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(ui::RADIUS_CHIP))
                .cursor_pointer()
                .text_color(palette.text_secondary)
                .hover(move |s| s.bg(hover).text_color(sky))
                .child(icon(name, 13.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, window, cx| act(view, window, cx)))
        };
        div()
            .w(px(140.))
            .relative()
            .child(field(&input, palette, window, cx).pr(px(60.)))
            .child(super::walk::probe(id.clone(), super::walk::Kind::Number(input.clone(), minimum, maximum)))
            .child(
                div()
                    .absolute()
                    .right(px(5.))
                    .top(px(5.))
                    .flex()
                    .gap(px(2.))
                    .child(spin(format!("{id}-down").into(), "minus", cx, Box::new(down)))
                    .child(spin(format!("{id}-up").into(), "plus", cx, Box::new(up))),
            )
    }
}

/// A value followed by its unit.
pub fn with_unit(editor: impl IntoElement, unit: impl Into<SharedString>, palette: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(editor)
        .child(div().text_size(px(12.5)).text_color(palette.text_tertiary).child(unit.into()))
}

// --- feedback ---

/// A notice: a tinted band with an icon, title and message.
pub fn info_bar(severity: Severity, title: Option<&str>, message: impl Into<SharedString>, palette: &Palette) -> Div {
    let (_, colour, name) = severity_colors(severity, palette);
    let message = message.into();
    let body = div()
        .flex()
        .flex_wrap()
        .gap_x(px(12.))
        .when_some(title.map(str::to_owned), |s, title| s.child(div().font_weight(FontWeight::SEMIBOLD).child(title)))
        .when(!message.is_empty(), |s| s.child(div().child(message)));
    ui::notice(name, colour, body, palette).my(px(4.))
}

/// A progress bar: filled to `value` (0 to 1), or indeterminate when unknown.
pub fn progress_bar(id: impl Into<ElementId>, value: Option<f32>, palette: &Palette) -> AnyElement {
    match value {
        Some(value) => ui::progress_bar(Some(value), 4., palette).w_full().into_any_element(),
        None => ui::progress_bar(None, 4., palette)
            .w_full()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .rounded_full()
                    .bg(glass::angled(90., palette.accent, palette.sky))
                    .w(gpui::relative(0.3))
                    .with_animation(id, Animation::new(Duration::from_millis(1600)).repeat(), |s, delta| {
                        s.left(gpui::relative(delta * 1.3 - 0.3))
                    }),
            )
            .into_any_element(),
    }
}

/// Busy indicator: three dots taking turns.
pub fn progress_ring(id: impl Into<SharedString>, palette: &Palette) -> AnyElement {
    let id: SharedString = id.into();
    let fill = palette.sky;
    let mut ring = div().flex_none().flex().items_center().gap(px(3.)).h(px(20.));
    for dot in 0..3 {
        ring = ring.child(
            div().size(px(5.)).rounded(px(3.)).bg(fill).with_animation(
                ElementId::Name(format!("{id}-{dot}").into()),
                Animation::new(Duration::from_millis(900)).repeat(),
                move |s, delta| {
                    let phase = (delta * 3.0 - dot as f32).rem_euclid(3.0);
                    s.opacity(if phase < 1.0 { 1.0 } else { 0.3 })
                },
            ),
        );
    }
    ring.into_any_element()
}

impl SettingsView {
    /// An expander header: clicking toggles the content below; `self.expanded` holds the state.
    pub fn expander_header(
        &self,
        id: impl Into<SharedString>,
        header: impl IntoElement,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id: SharedString = id.into();
        let open = self.expanded.contains(&id);
        let key = id.clone();
        let hover = glass::pane_hover(palette);
        div()
            .id(ElementId::Name(id))
            .px(px(18.))
            .py(px(12.))
            .min_h(px(52.))
            .rounded(px(ui::RADIUS_PANEL))
            .bg(glass::panel_fill(palette))
            .border_1()
            .border_color(if open { glass::lit_edge(palette) } else { glass::edge(palette) })
            .hover(move |s| s.bg(hover))
            .flex()
            .items_center()
            .gap(px(16.))
            .cursor_pointer()
            .child(div().flex_1().min_w_0().child(header))
            .child(icon(if open { "chevron-up" } else { "chevron-down" }, 14.).text_color(if open { palette.sky } else { palette.text_secondary }))
            .on_click(cx.listener(move |view, _, _, cx| {
                if !view.expanded.remove(&key) {
                    view.expanded.insert(key.clone());
                }
                cx.notify();
            }))
    }
}

/// A dialog over the whole page, dimming the page beneath.
pub fn dialog_card(
    dialog: &Dialog,
    body: AnyElement,
    scroll: &gpui::ScrollHandle,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let mut buttons = div().flex().gap(px(8.)).justify_end();
    let answer = |button: DialogButton| {
        move |view: &mut SettingsView, window: &mut Window, cx: &mut Context<SettingsView>| {
            view.answer_dialog(button, window, cx)
        }
    };
    let make = |which: DialogButton, text: &str, cx: &mut Context<SettingsView>| {
        let enabled = which != DialogButton::Primary || dialog.primary_enabled;
        let id = match which {
            DialogButton::Primary => "dialog-primary",
            DialogButton::Secondary => "dialog-secondary",
            DialogButton::Close => "dialog-close",
        };
        if dialog.default == which {
            accent_button(id, text.to_owned(), enabled, palette, cx, answer(which)).flex_1()
        } else {
            button(id, text.to_owned(), enabled, palette, cx, answer(which)).flex_1()
        }
    };
    if let Some(text) = &dialog.primary {
        buttons = buttons.child(make(DialogButton::Primary, text, cx));
    }
    if let Some(text) = &dialog.secondary {
        buttons = buttons.child(make(DialogButton::Secondary, text, cx));
    }
    if let Some(text) = &dialog.close {
        buttons = buttons.child(make(DialogButton::Close, text, cx));
    }
    ui::scrim("settings-dialog-smoke", palette)
        .top_0()
        .left_0()
        .child(
            div()
                .id("settings-dialog")
                .w(px(dialog.width))
                .max_w_full()
                .max_h(gpui::relative(0.9))
                .rounded(px(ui::RADIUS_DIALOG))
                .bg(glass::modal(palette))
                .border_1()
                .border_color(glass::edge_strong(palette))
                .shadow_2xl()
                .text_color(palette.text)
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id("settings-dialog-body")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(scroll)
                                .px(px(24.))
                                .pt(px(22.))
                                .pb(px(8.))
                                .flex()
                                .flex_col()
                                .gap(px(12.))
                                .text_size(px(13.5))
                                .child(div().text_size(px(18.)).font_weight(FontWeight::EXTRA_BOLD).child(dialog.title.clone()))
                                .child(body),
                        )
                        .child(ui::scrollbar("settings-dialog-bar", scroll, palette).absolute().top(px(16.)).bottom(px(4.)).right(px(6.))),
                )
                .child(div().px(px(24.)).pt(px(12.)).pb(px(22.)).child(buttons)),
        )
        .into_any_element()
}
