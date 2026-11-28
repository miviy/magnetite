//! Eisenhower matrix.
//!
//! Tasks of the current selection are sorted into four quadrants by
//! *urgency* (automatic from the due date unless set by hand) and
//! *importance* (★ important or High priority):
//!
//! ```text
//!                 URGENT        NOT URGENT
//! IMPORTANT       Do first      Schedule
//! NOT IMPORTANT   Delegate      Eliminate
//! ```
//!
//! Tasks are dragged between quadrants to change those properties, created
//! from each quadrant's inline field, and completed with their round
//! checkbox. Rows are custom painted (one widget per row) and every quadrant
//! only lays out the rows that are scrolled into view.
//!
//! Like the board, each frame runs in two phases: a **render** phase that
//! only borrows the store and collects [`Action`]s, then an **apply** phase
//! that mutates [`AppState`]. Nothing is marked dirty by just looking.

use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use chrono::{NaiveDate, NaiveDateTime};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Id, Layout, Painter, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, TextStyle, UiBuilder, Vec2,
};
use egui::epaint::TextShape;
use egui::text::{LayoutJob, TextFormat};

use crate::model::{Id as TaskId, Priority, Task, TaskStore};
use crate::state::{priority_rank, AppState, Selection};
use crate::theme::{self, Palette};
use crate::views::kanban::{self, ROLLED_MSG};
use crate::views::{self, DragTask};
use crate::widgets;

// ---------------------------------------------------------------------------
// Layout constants
// ---------------------------------------------------------------------------

const GAP: f32 = 10.0;
const MIN_Q_W: f32 = 210.0;
const MIN_Q_H: f32 = 150.0;
/// Left gutter holding the rotated IMPORTANT / NOT IMPORTANT labels.
const AXIS_W: f32 = 18.0;
/// Top strip holding the URGENT / NOT URGENT labels.
const AXIS_H: f32 = 18.0;
const Q_RADIUS: u8 = 10;
const Q_PAD: f32 = 8.0;
const HEADER_H: f32 = 26.0;
const ROW_GAP: f32 = 2.0;
const ROW_RADIUS: u8 = 6;
const ROW_PAD_X: f32 = 6.0;
const CHECK_R: f32 = 7.0;
const META_GAP: f32 = 6.0;
/// Upper bound for the "urgent when due within N days" control.
const MAX_URGENT_DAYS: u32 = 60;

// ---------------------------------------------------------------------------
// Quadrants (pure)
// ---------------------------------------------------------------------------

/// One of the four Eisenhower quadrants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quadrant {
    /// Urgent and important.
    DoFirst,
    /// Important, not urgent.
    Schedule,
    /// Urgent, not important.
    Delegate,
    /// Neither urgent nor important.
    Eliminate,
}

impl Quadrant {
    /// Grid order: top-left, top-right, bottom-left, bottom-right.
    pub const ALL: [Quadrant; 4] = [Quadrant::DoFirst, Quadrant::Schedule, Quadrant::Delegate, Quadrant::Eliminate];

    pub fn from_flags(urgent: bool, important: bool) -> Self {
        match (urgent, important) {
            (true, true) => Quadrant::DoFirst,
            (false, true) => Quadrant::Schedule,
            (true, false) => Quadrant::Delegate,
            (false, false) => Quadrant::Eliminate,
        }
    }

    pub fn urgent(self) -> bool {
        matches!(self, Quadrant::DoFirst | Quadrant::Delegate)
    }

    pub fn important(self) -> bool {
        matches!(self, Quadrant::DoFirst | Quadrant::Schedule)
    }

    /// Position in [`Quadrant::ALL`].
    pub fn index(self) -> usize {
        match self {
            Quadrant::DoFirst => 0,
            Quadrant::Schedule => 1,
            Quadrant::Delegate => 2,
            Quadrant::Eliminate => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Quadrant::DoFirst => "Do first",
            Quadrant::Schedule => "Schedule",
            Quadrant::Delegate => "Delegate",
            Quadrant::Eliminate => "Eliminate",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Quadrant::DoFirst => "Do it now",
            Quadrant::Schedule => "Decide when",
            Quadrant::Delegate => "Delegate or batch",
            Quadrant::Eliminate => "Drop it or do later",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Quadrant::DoFirst => "Urgent and important: deadlines and crises. Do these first.",
            Quadrant::Schedule => "Important but not urgent: goals, studying, planning. Decide when to do them.",
            Quadrant::Delegate => "Urgent but not important: interruptions and busywork. Delegate, batch or timebox.",
            Quadrant::Eliminate => "Neither urgent nor important: distractions. Drop them or do them later.",
        }
    }

    fn empty_text(self) -> &'static str {
        match self {
            Quadrant::DoFirst => "Nothing urgent and important",
            Quadrant::Schedule => "No important plans yet",
            Quadrant::Delegate => "Nothing to delegate",
            Quadrant::Eliminate => "Nothing to drop",
        }
    }

    fn tint(self, pal: &Palette) -> Color32 {
        match self {
            Quadrant::DoFirst => pal.danger,
            Quadrant::Schedule => pal.accent,
            Quadrant::Delegate => pal.warn,
            Quadrant::Eliminate => pal.muted,
        }
    }
}

/// The quadrant a task belongs to today.
pub fn quadrant_of(t: &Task, today: NaiveDate, auto_urgent_days: u32) -> Quadrant {
    Quadrant::from_flags(t.is_urgent(today, auto_urgent_days), t.is_important())
}

/// Order inside a quadrant: open before done, overdue first, then by due
/// moment (undated last), then by priority. Ties keep the incoming order.
pub fn cmp_in_quadrant(a: &Task, b: &Task, now: NaiveDateTime) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    a.is_done()
        .cmp(&b.is_done())
        .then_with(|| b.is_overdue(now).cmp(&a.is_overdue(now)))
        .then_with(|| match (a.due_datetime(), b.due_datetime()) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| priority_rank(a.priority).cmp(&priority_rank(b.priority)))
}

/// Split tasks into quadrants (indexed like [`Quadrant::ALL`]), each sorted
/// with [`cmp_in_quadrant`] (stable, so ties keep the incoming order).
pub fn group<'a>(tasks: &[&'a Task], today: NaiveDate, days: u32, now: NaiveDateTime) -> [Vec<&'a Task>; 4] {
    let mut out: [Vec<&'a Task>; 4] = Default::default();
    for &t in tasks {
        out[quadrant_of(t, today, days).index()].push(t);
    }
    for v in &mut out {
        v.sort_by(|a, b| cmp_in_quadrant(a, b, now));
    }
    out
}

/// What moving a task into a quadrant changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MoveOutcome {
    pub changed: bool,
    /// High priority was lowered to Medium (High always counts as important).
    pub lowered_priority: bool,
}

/// Change the fewest fields so that `t` lands in `q`:
///
/// * importance: becomes important by setting ★ when needed; leaving the
///   important row clears ★ and lowers High priority to Medium (otherwise
///   the task would bounce straight back);
/// * urgency: set explicitly (`urgent = Some(..)`) only when the current
///   effective urgency differs, so an *automatic* urgency that already
///   matches keeps following the due date.
pub fn move_into(t: &mut Task, q: Quadrant, today: NaiveDate, days: u32) -> MoveOutcome {
    let before = (t.important, t.urgent, t.priority);
    let mut lowered_priority = false;
    if q.important() {
        if !t.is_important() {
            t.important = true;
        }
    } else {
        t.important = false;
        if t.priority == Priority::High {
            t.priority = Priority::Medium;
            lowered_priority = true;
        }
    }
    if t.is_urgent(today, days) != q.urgent() {
        t.urgent = Some(q.urgent());
    }
    MoveOutcome { changed: (t.important, t.urgent, t.priority) != before, lowered_priority }
}

/// Size of the matrix content (axis labels + grid): fills `avail`, but never
/// smaller than the minimum quadrant sizes allow (the view scrolls then).
pub fn content_size(avail: Vec2) -> Vec2 {
    // `f32::max` ignores NaN, so a degenerate size falls back to the minimum.
    vec2(avail.x.max(AXIS_W + 2.0 * MIN_Q_W + GAP), avail.y.max(AXIS_H + 2.0 * MIN_Q_H + GAP))
}

/// Four equal quadrant rects inside `grid` with [`GAP`] between them, in
/// [`Quadrant::ALL`] order.
pub fn quadrant_rects(grid: Rect) -> [Rect; 4] {
    let w = ((grid.width() - GAP) * 0.5).max(0.0);
    let h = ((grid.height() - GAP) * 0.5).max(0.0);
    let (x0, y0) = (grid.left(), grid.top());
    let (x1, y1) = (x0 + w + GAP, y0 + h + GAP);
    let size = vec2(w, h);
    [
        Rect::from_min_size(pos2(x0, y0), size),
        Rect::from_min_size(pos2(x1, y0), size),
        Rect::from_min_size(pos2(x0, y1), size),
        Rect::from_min_size(pos2(x1, y1), size),
    ]
}

// ---------------------------------------------------------------------------
// Session UI state (egui temp memory)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MatrixUi {
    /// Text of each quadrant's inline "add" field.
    add_text: [String; 4],
    /// Re-focus this quadrant's add field next frame (after Enter).
    focus: Option<Quadrant>,
    /// Pointer offset inside the row being dragged.
    grab: Vec2,
    /// Row width (for the drag ghost).
    row_w: f32,
}

fn mem_id() -> Id {
    Id::new("tempo_matrix_ui")
}

// ---------------------------------------------------------------------------
// Render phase data
// ---------------------------------------------------------------------------

struct View<'a> {
    store: &'a TaskStore,
    pal: Palette,
    text: Color32,
    today: NaiveDate,
    now: NaiveDateTime,
    days: u32,
    selected: Option<TaskId>,
    drag: Option<TaskId>,
    /// Current quadrant of the dragged task.
    drag_q: Option<Quadrant>,
    popup_open: bool,
    /// Several lists are visible: show a list colour dot on rows.
    list_dots: bool,
    body: FontId,
    small: FontId,
    row_h: f32,
}

#[derive(Debug)]
enum Action {
    Select(TaskId),
    Toggle(TaskId),
    Drop { task: TaskId, q: Quadrant },
    Create { q: Quadrant, title: String },
}

#[derive(Default)]
struct Out {
    actions: Vec<Action>,
    /// Row whose context menu is open (shown after the render phase).
    menu: Option<(Response, TaskId)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tip {
    Due,
    Important,
    Priority,
    ManualUrgency,
}

struct RowMeta {
    galley: Arc<Galley>,
    /// x offset from the row's left edge.
    x: f32,
    color: Color32,
    tip: Tip,
}

struct RowLayout {
    title: Arc<Galley>,
    title_x: f32,
    /// List colour dot (x offset, colour).
    dot: Option<(f32, Color32)>,
    meta: Vec<RowMeta>,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let mut ms: MatrixUi = ui.ctx().data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<MatrixUi>(mem_id())));
    matrix(ui, st, &mut ms);
    ui.ctx().data_mut(|d| d.insert_temp(mem_id(), ms));
}

fn matrix(ui: &mut egui::Ui, st: &mut AppState, ms: &mut MatrixUi) {
    toolbar(ui, st);
    ui.add_space(4.0);

    let ids = st.query(false);
    let drag = egui::DragAndDrop::payload::<DragTask>(ui.ctx()).map(|p| p.0);
    let days = st.settings.auto_urgent_days;
    let (actions, menu) = {
        let store = &st.store;
        let tasks = kanban::resolve(store, &ids);
        let style = ui.style().clone();
        let body = TextStyle::Body.resolve(&style);
        let small = TextStyle::Small.resolve(&style);
        let body_h = ui.painter().fonts_mut(|f| f.row_height(&body));
        let v = View {
            store,
            pal: theme::palette(ui, &st.settings),
            text: ui.visuals().text_color(),
            today: st.today,
            now: st.now,
            days,
            selected: st.selected_task,
            drag,
            drag_q: drag.and_then(|id| store.task(id)).map(|t| quadrant_of(t, st.today, days)),
            popup_open: egui::Popup::is_any_open(ui.ctx()),
            list_dots: !matches!(st.selection, Selection::List(_)),
            body,
            small,
            row_h: (body_h + 10.0).max(26.0).round(),
        };
        let quads = group(&tasks, v.today, v.days, v.now);
        let mut out = Out::default();
        render(ui, &v, &quads, ms, &mut out);
        paint_ghost(ui, &v, ms);
        (out.actions, out.menu)
    };

    if let Some((resp, id)) = menu {
        resp.context_menu(|ui| {
            urgency_menu(ui, st, id);
            ui.separator();
            views::task_context_menu(ui, st, id);
        });
    }
    apply(st, ms, actions);
}

fn toolbar(ui: &mut egui::Ui, st: &mut AppState) {
    let h = ui.spacing().interact_size.y;
    let days = st.settings.auto_urgent_days;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::right_to_left(Align::Center), |ui| {
        let weak = ui.visuals().weak_text_color();
        ui.add(egui::Label::new(RichText::new("ℹ").size(15.0).color(weak)).sense(Sense::hover()))
            .on_hover_ui(|ui| info_tooltip(ui, days));

        let mut d = days.min(MAX_URGENT_DAYS);
        let suffix = if d == 1 { " day" } else { " days" };
        ui.add(egui::DragValue::new(&mut d).range(0..=MAX_URGENT_DAYS).speed(0.1).suffix(suffix)).on_hover_text(
            "Tasks without a manual urgency count as urgent when due within this many days \
             (0 = due today or overdue). Drag or click to edit.",
        );
        if d != days {
            st.settings.auto_urgent_days = d;
            st.settings_dirty = true;
        }
        ui.label(RichText::new("Urgent if due within").small().color(weak));
        ui.add_space(8.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let hint = "Drag tasks between quadrants \u{00b7} right-click a task to set its urgency";
            ui.add(egui::Label::new(RichText::new(hint).small().color(weak)).truncate());
        });
    });
}

fn info_tooltip(ui: &mut egui::Ui, days: u32) {
    ui.set_max_width(320.0);
    ui.label(RichText::new("Eisenhower matrix").strong());
    let when = match days {
        0 => "today (or is overdue)".to_owned(),
        1 => "within 1 day (or is overdue)".to_owned(),
        n => format!("within {n} days (or is overdue)"),
    };
    ui.label(format!(
        "Urgency is automatic: a task is urgent when it is due {when}, unless you set its urgency \
         by hand (right-click \u{2192} Urgency)."
    ));
    ui.label("Importance: a task is important when it is marked \u{2605} important or has High priority.");
    ui.label("Drag a task to another quadrant to change its urgency and importance.");
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render(ui: &mut egui::Ui, v: &View, quads: &[Vec<&Task>; 4], ms: &mut MatrixUi, out: &mut Out) {
    let size = content_size(ui.available_size());
    egui::ScrollArea::both().id_salt("matrix_scroll").auto_shrink([false, false]).show(ui, |ui| {
        let (_, rect) = ui.allocate_space(size);
        let grid = Rect::from_min_max(pos2(rect.left() + AXIS_W, rect.top() + AXIS_H), rect.max);
        let rects = quadrant_rects(grid);
        paint_axes(ui.painter(), v, rect, &rects);
        for q in Quadrant::ALL {
            let i = q.index();
            quadrant_ui(ui, v, q, rects[i], &quads[i], ms, out);
        }
    });
}

/// URGENT / NOT URGENT above the columns, IMPORTANT / NOT IMPORTANT rotated
/// along the left edge.
fn paint_axes(painter: &Painter, v: &View, rect: Rect, rects: &[Rect; 4]) {
    let label = |s: &str| {
        let format = TextFormat {
            font_id: theme::bold(10.5),
            color: v.pal.muted,
            extra_letter_spacing: 1.2,
            ..Default::default()
        };
        painter.layout_job(LayoutJob::single_section(s.to_owned(), format))
    };
    let top_y = rect.top() + AXIS_H * 0.5;
    for (s, r) in [("URGENT", rects[0]), ("NOT URGENT", rects[1])] {
        let g = label(s);
        painter.galley(pos2(r.center().x, top_y) - g.size() * 0.5, g, v.pal.muted);
    }
    let left_x = rect.left() + AXIS_W * 0.5;
    for (s, r) in [("IMPORTANT", rects[0]), ("NOT IMPORTANT", rects[2])] {
        let g = label(s);
        // Skip rather than overlap when the row is shorter than the label.
        if g.size().x > r.height() {
            continue;
        }
        let pos = pos2(left_x, r.center().y) - g.size() * 0.5;
        painter.add(TextShape::new(pos, g, v.pal.muted).with_angle_and_anchor(-FRAC_PI_2, Align2::CENTER_CENTER));
    }
}

fn quadrant_ui(
    ui: &mut egui::Ui,
    v: &View,
    q: Quadrant,
    rect: Rect,
    tasks: &[&Task],
    ms: &mut MatrixUi,
    out: &mut Out,
) {
    let mut qui =
        ui.new_child(UiBuilder::new().id_salt(("matrix_q", q)).max_rect(rect).layout(Layout::top_down(Align::Min)));
    let zone = qui.interact(rect, Id::new(("matrix_zone", q)), Sense::hover());
    let hovering = v.drag.is_some() && zone.dnd_hover_payload::<DragTask>().is_some();
    let target = hovering && v.drag_q != Some(q);

    // Tinted background; stronger while a task from elsewhere hovers it.
    let tint = q.tint(&v.pal);
    let dark = qui.visuals().dark_mode;
    let base = qui.visuals().faint_bg_color;
    let (fill, stroke) = if target {
        (base.lerp_to_gamma(tint, 0.16), Stroke::new(2.0, tint))
    } else {
        (base.lerp_to_gamma(tint, if dark { 0.07 } else { 0.06 }), Stroke::new(1.0, tint.gamma_multiply(0.35)))
    };
    qui.painter().rect_filled(rect, Q_RADIUS, fill);
    qui.painter().rect_stroke(rect, Q_RADIUS, stroke, StrokeKind::Inside);

    let inner = rect.shrink(Q_PAD);
    if inner.width() < 40.0 || inner.height() < HEADER_H + 20.0 {
        return;
    }
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), HEADER_H));
    quadrant_header(&mut qui, v, q, header, tasks);

    let add_h = qui.spacing().interact_size.y;
    let add_rect = Rect::from_min_max(pos2(inner.left(), inner.bottom() - add_h), inner.max);
    let rows_rect = Rect::from_min_max(pos2(inner.left(), header.bottom() + 2.0), pos2(inner.right(), add_rect.top() - 6.0));

    if rows_rect.height() > 8.0 {
        if tasks.is_empty() {
            let (text, c) = if target { ("Drop to move here", tint) } else { (q.empty_text(), v.pal.muted) };
            qui.painter().text(rows_rect.center(), Align2::CENTER_CENTER, text, v.small.clone(), c);
        } else {
            let mut rui = qui.new_child(
                UiBuilder::new().id_salt(("matrix_rows", q)).max_rect(rows_rect).layout(Layout::top_down(Align::Min)),
            );
            rui.spacing_mut().item_spacing.y = ROW_GAP;
            egui::ScrollArea::vertical().id_salt(("matrix_scroll", q)).auto_shrink([false, false]).show_rows(
                &mut rui,
                v.row_h,
                tasks.len(),
                |ui, range| {
                    let w = ui.available_width();
                    for t in tasks.get(range).unwrap_or_default() {
                        let (_, r) = ui.allocate_space(vec2(w, v.row_h));
                        row(ui, v, t, r, ms, out);
                    }
                },
            );
        }
    }

    add_field(&mut qui, v, q, add_rect, ms, out);

    if let Some(p) = zone.dnd_release_payload::<DragTask>() {
        out.actions.push(Action::Drop { task: p.0, q });
    }
}

fn quadrant_header(ui: &mut egui::Ui, v: &View, q: Quadrant, rect: Rect, tasks: &[&Task]) {
    let painter = ui.painter();
    let cy = rect.center().y;
    let tint = q.tint(&v.pal);
    painter.circle_filled(pos2(rect.left() + 5.0, cy), 4.5, tint);

    let title = kanban::single_line(painter, q.title().to_owned(), theme::bold(14.5), v.text, rect.width() - 16.0);
    let title_x = rect.left() + 16.0;
    let title_w = title.size().x;
    painter.galley(pos2(title_x, cy - title.size().y * 0.5), title, v.text);

    // Count badge.
    let count = painter.layout_no_wrap(tasks.len().to_string(), v.small.clone(), v.pal.muted);
    let bw = count.size().x + 12.0;
    let badge = Rect::from_min_size(pos2(title_x + title_w + 8.0, cy - 9.0), vec2(bw, 18.0));
    if badge.right() <= rect.right() {
        painter.rect_filled(badge, 9, v.pal.muted.gamma_multiply(0.16));
        painter.galley(badge.center() - count.size() * 0.5, count, v.pal.muted);
    }

    // Subtitle, right-aligned, only when there is room for it.
    let sub_left = badge.right() + 10.0;
    let sub_w = rect.right() - sub_left;
    if sub_w > 40.0 {
        let g = kanban::single_line(painter, q.subtitle().to_owned(), v.small.clone(), v.pal.muted, sub_w);
        painter.galley(pos2(rect.right() - g.size().x, cy - g.size().y * 0.5), g, v.pal.muted);
    }

    let done = tasks.iter().filter(|t| t.is_done()).count();
    ui.interact(rect, Id::new(("matrix_hdr", q)), Sense::hover()).on_hover_ui(|ui| {
        ui.set_max_width(300.0);
        ui.label(RichText::new(q.title()).strong());
        ui.label(q.description());
        let n = tasks.len();
        let mut s = if n == 1 { "1 task".to_owned() } else { format!("{n} tasks") };
        if done > 0 {
            s.push_str(&format!(" ({done} done)"));
        }
        ui.weak(s);
    });
}

fn add_field(ui: &mut egui::Ui, v: &View, q: Quadrant, rect: Rect, ms: &mut MatrixUi, out: &mut Out) {
    let i = q.index();
    let id = Id::new(("matrix_add", q));
    let mut aui =
        ui.new_child(UiBuilder::new().id_salt(("matrix_add_ui", q)).max_rect(rect).layout(Layout::left_to_right(Align::Center)));
    let r = aui
        .add(
            egui::TextEdit::singleline(&mut ms.add_text[i])
                .id(id)
                .hint_text(RichText::new("+ Add task").color(v.pal.muted))
                .desired_width(rect.width()),
        )
        .on_hover_text(format!("Add a task to \u{201c}{}\u{201d} \u{00b7} Enter adds, Esc cancels", q.title()));
    if ms.focus == Some(q) {
        r.request_focus();
        ms.focus = None;
    }
    if r.lost_focus() {
        let (enter, esc) = aui.input(|inp| (inp.key_pressed(egui::Key::Enter), inp.key_pressed(egui::Key::Escape)));
        if esc {
            ms.add_text[i].clear();
        } else if enter {
            let title = ms.add_text[i].trim();
            if !title.is_empty() {
                out.actions.push(Action::Create { q, title: title.to_owned() });
                ms.add_text[i].clear();
                ms.focus = Some(q);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn row(ui: &mut egui::Ui, v: &View, t: &Task, rect: Rect, ms: &mut MatrixUi, out: &mut Out) {
    let resp = ui.interact(rect, Id::new(("matrix_row", t.id)), Sense::click_and_drag());
    resp.widget_info(|| {
        let action = if t.is_done() { "Space marks it not done" } else { "Space marks it done" };
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{}. Enter opens it; {action}", t.title))
    });
    resp.dnd_set_drag_payload(DragTask(t.id));
    if resp.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin()).filter(|p| rect.contains(*p));
        if let Some(p) = origin.or_else(|| resp.interact_pointer_pos()) {
            ms.grab = p - rect.min;
        }
        ms.row_w = rect.width();
    }
    let dragging = v.drag == Some(t.id);
    let check_c = pos2(rect.left() + ROW_PAD_X + CHECK_R, rect.center().y);
    let check = Rect::from_center_size(check_c, Vec2::splat(CHECK_R * 2.0 + 6.0));
    let hover_pos = if dragging { None } else { resp.hover_pos() };
    let check_hot = hover_pos.is_some_and(|p| check.contains(p));
    if check_hot {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let visible = ui.is_rect_visible(rect);
    // Hidden rows (show_rows adds one past the viewport) need no text layout.
    let lay = (visible || hover_pos.is_some()).then(|| layout_row(ui.painter(), v, t, rect.width()));
    if let (true, Some(lay)) = (visible, &lay) {
        if dragging {
            paint_slot(ui.painter(), rect, &v.pal);
        } else {
            paint_row(ui.painter(), rect, v, t, lay, resp.hovered(), check_hot);
        }
    }

    if resp.clicked() {
        // A keyboard activation has no pointer position: Space toggles the
        // completion checkbox, Enter selects the task.
        let toggle = match resp.interact_pointer_pos() {
            Some(p) => check.contains(p),
            None => ui.input(|i| i.key_pressed(egui::Key::Space)),
        };
        out.actions.push(if toggle { Action::Toggle(t.id) } else { Action::Select(t.id) });
    }

    let resp = match (hover_pos, &lay) {
        (Some(p), Some(lay)) => {
            let x = p.x - rect.left();
            match lay.meta.iter().find(|m| x >= m.x - 2.0 && x <= m.x + m.galley.size().x + 2.0) {
                Some(m) => {
                    let tip = m.tip;
                    resp.on_hover_ui(|ui| meta_tooltip(ui, v, t, tip))
                }
                None if x > lay.title_x => resp.on_hover_ui(|ui| row_tooltip(ui, v, t, lay.title.elided)),
                None => resp,
            }
        }
        _ => resp,
    };
    if resp.secondary_clicked() || (v.popup_open && resp.context_menu_opened()) {
        out.menu = Some((resp, t.id));
    }
}

fn layout_row(painter: &Painter, v: &View, t: &Task, w: f32) -> RowLayout {
    let pal = &v.pal;
    // Meta items from the right edge leftwards.
    let mut meta: Vec<RowMeta> = Vec::new();
    let mut right = w - ROW_PAD_X;
    let mut push = |text: String, color: Color32, tip: Tip| {
        let galley = painter.layout_no_wrap(text, v.small.clone(), color);
        right -= galley.size().x;
        meta.push(RowMeta { galley, x: right, color, tip });
        right -= META_GAP;
    };
    if let Some((s, c)) = widgets::due_label(t, v.now, pal) {
        push(s, c, Tip::Due);
    }
    if t.important {
        push("★".to_owned(), pal.warn, Tip::Important);
    }
    if t.priority != Priority::None {
        push(t.priority.bangs().to_owned(), widgets::priority_color(t.priority, pal), Tip::Priority);
    }
    if t.urgent.is_some() {
        push("📌".to_owned(), pal.muted, Tip::ManualUrgency);
    }

    let mut x = ROW_PAD_X + CHECK_R * 2.0 + 8.0;
    let dot = if v.list_dots {
        let d = Some((x + 3.0, widgets::list_color(v.store, t.list)));
        x += 12.0;
        d
    } else {
        None
    };
    // Drop meta items that would squeeze the title below a readable width.
    let min_title = 60.0_f32.min(w * 0.4);
    while meta.last().is_some_and(|m| m.x < x + min_title) {
        meta.pop();
    }
    let title_right = meta.last().map_or(w - ROW_PAD_X, |m| m.x - META_GAP);
    let title = kanban::title_galley(painter, t, v.body.clone(), (title_right - x).max(10.0), 1, v.text, v.pal.muted);
    RowLayout { title, title_x: x, dot, meta }
}

fn paint_row(painter: &Painter, rect: Rect, v: &View, t: &Task, lay: &RowLayout, hovered: bool, check_hot: bool) {
    let mut p = painter.clone();
    if v.selected == Some(t.id) {
        p.rect_filled(rect, ROW_RADIUS, v.pal.accent.gamma_multiply(0.2));
        p.rect_stroke(rect, ROW_RADIUS, Stroke::new(1.0, v.pal.accent.gamma_multiply(0.7)), StrokeKind::Inside);
    } else if hovered {
        p.rect_filled(rect, ROW_RADIUS, v.text.gamma_multiply(0.07));
    }
    if t.is_done() {
        p.multiply_opacity(0.55);
    }
    let ring = if t.priority == Priority::None { v.pal.muted } else { widgets::priority_color(t.priority, &v.pal) };
    let cy = rect.center().y;
    kanban::paint_check(&p, pos2(rect.left() + ROW_PAD_X + CHECK_R, cy), CHECK_R, t.is_done(), check_hot, ring, &v.pal);
    if let Some((x, c)) = lay.dot {
        p.circle_filled(pos2(rect.left() + x, cy), 3.0, c);
    }
    p.galley(pos2(rect.left() + lay.title_x, cy - lay.title.size().y * 0.5), lay.title.clone(), v.text);
    for m in &lay.meta {
        p.galley(pos2(rect.left() + m.x, cy - m.galley.size().y * 0.5), m.galley.clone(), m.color);
    }
}

/// Placeholder painted where the dragged row came from.
fn paint_slot(painter: &Painter, rect: Rect, pal: &Palette) {
    painter.rect_filled(rect, ROW_RADIUS, pal.accent.gamma_multiply(0.07));
    painter.rect_stroke(rect, ROW_RADIUS, Stroke::new(1.0, pal.accent.gamma_multiply(0.45)), StrokeKind::Inside);
}

/// The dragged row follows the pointer on a tooltip layer.
fn paint_ghost(ui: &egui::Ui, v: &View, ms: &MatrixUi) {
    let Some(id) = v.drag else { return };
    let Some(t) = v.store.task(id) else { return };
    let Some(p) = ui.ctx().pointer_latest_pos() else { return };
    let w = ms.row_w.max(160.0);
    let size = vec2(w, v.row_h);
    let grab = vec2(ms.grab.x.clamp(0.0, size.x), ms.grab.y.clamp(0.0, size.y));
    let rect = Rect::from_min_size(p - grab, size);
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::new("matrix_ghost")));
    painter.add(ui.visuals().popup_shadow.as_shape(rect, CornerRadius::same(ROW_RADIUS)));
    painter.rect_filled(rect, ROW_RADIUS, v.pal.card);
    painter.rect_stroke(rect, ROW_RADIUS, Stroke::new(1.0, v.pal.border), StrokeKind::Inside);
    let lay = layout_row(&painter, v, t, w);
    paint_row(&painter, rect, v, t, &lay, false, false);
}

fn row_tooltip(ui: &mut egui::Ui, v: &View, t: &Task, elided: bool) {
    ui.set_max_width(320.0);
    if elided {
        ui.label(t.title.as_str());
    }
    if v.list_dots {
        if let Some(l) = v.store.list(t.list) {
            let name = match l.folder.and_then(|f| v.store.folder(f)) {
                Some(f) => format!("{} / {}", f.name, l.name),
                None => l.name.clone(),
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new("●").color(theme::rgb(l.color)));
                ui.weak(name);
            });
        }
    }
}

fn meta_tooltip(ui: &mut egui::Ui, v: &View, t: &Task, tip: Tip) {
    match tip {
        Tip::Due => {
            if let Some(d) = t.due {
                let mut s = d.format("%A, %B %-d, %Y").to_string();
                if let Some(time) = t.due_time {
                    s.push_str(" at ");
                    s.push_str(&widgets::friendly_time(time));
                }
                ui.label(format!("Due {s}"));
                if t.is_overdue(v.now) {
                    ui.colored_label(v.pal.danger, "Overdue");
                }
            }
        }
        Tip::Important => {
            ui.label("Marked important");
        }
        Tip::Priority => {
            ui.label(format!("{} priority", t.priority.label()));
            if t.priority == Priority::High {
                ui.weak("High priority always counts as important");
            }
        }
        Tip::ManualUrgency => {
            let what = if t.urgent == Some(true) { "urgent" } else { "not urgent" };
            ui.label(format!("Urgency set by hand: {what}"));
            ui.weak("Right-click \u{2192} Urgency \u{2192} Automatic to follow the due date again");
        }
    }
}

// ---------------------------------------------------------------------------
// Context menu (urgency) and apply phase
// ---------------------------------------------------------------------------

/// "Urgency" radio items shown above the shared task menu.
fn urgency_menu(ui: &mut egui::Ui, st: &mut AppState, id: TaskId) {
    let Some(t) = st.store.task(id) else { return };
    let cur = t.urgent;
    let mut probe = t.clone();
    probe.urgent = None;
    let auto_now = probe.is_urgent(st.today, st.settings.auto_urgent_days);
    ui.label(RichText::new("Urgency").small().color(ui.visuals().weak_text_color()));
    let auto = format!("Automatic ({})", if auto_now { "urgent now" } else { "not urgent now" });
    let items: [(Option<bool>, &str); 3] = [(None, &auto), (Some(true), "Urgent"), (Some(false), "Not urgent")];
    for (val, label) in items {
        if ui.radio(cur == val, label).clicked() {
            if cur != val {
                if let Some(t) = st.store.task_mut(id) {
                    t.urgent = val;
                }
            }
            ui.close();
        }
    }
}

fn apply(st: &mut AppState, ms: &mut MatrixUi, actions: Vec<Action>) {
    for a in actions {
        match a {
            Action::Select(id) => st.select_task(id),
            Action::Toggle(id) => {
                if st.store.toggle_done(id) {
                    st.toast_ok(ROLLED_MSG);
                }
            }
            Action::Drop { task, q } => drop_into(st, task, q),
            Action::Create { q, title } => {
                if create_in(st, q, &title).is_none() {
                    ms.focus = None;
                }
            }
        }
    }
}

/// Move a dropped task into `q`, touching the store only if something changes.
fn drop_into(st: &mut AppState, id: TaskId, q: Quadrant) {
    let Some(orig) = st.store.task(id) else { return };
    let mut t = orig.clone();
    let outcome = move_into(&mut t, q, st.today, st.settings.auto_urgent_days);
    if !outcome.changed {
        return;
    }
    if let Some(dst) = st.store.task_mut(id) {
        *dst = t;
    }
    if outcome.lowered_priority {
        st.toast("Priority lowered from High to Medium \u{2014} High priority always counts as important");
    }
    kanban::report_if_hidden(st, id, false);
}

/// Create a task in the selection's default list, placed in `q`.
fn create_in(st: &mut AppState, q: Quadrant, title: &str) -> Option<TaskId> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let list = st.default_list_for_selection();
    let id = kanban::add_task_for_view(st, list, title);
    let (today, days) = (st.today, st.settings.auto_urgent_days);
    if let Some(t) = st.store.task_mut(id) {
        move_into(t, q, today, days);
    }
    kanban::report_if_hidden(st, id, true);
    Some(id)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, NaiveTime};
    use egui::Pos2;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    const TODAY: (i32, u32, u32) = (2026, 11, 18);

    fn today() -> NaiveDate {
        d(TODAY.0, TODAY.1, TODAY.2)
    }

    fn noon() -> NaiveDateTime {
        today().and_hms_opt(12, 0, 0).unwrap()
    }

    fn task(id: TaskId) -> Task {
        Task::new(id, 1, format!("t{id}"))
    }

    #[test]
    fn quadrant_flags_roundtrip() {
        for q in Quadrant::ALL {
            assert_eq!(Quadrant::from_flags(q.urgent(), q.important()), q);
            assert_eq!(Quadrant::ALL[q.index()], q);
        }
        assert_eq!(Quadrant::from_flags(true, true), Quadrant::DoFirst);
        assert_eq!(Quadrant::from_flags(false, true), Quadrant::Schedule);
        assert_eq!(Quadrant::from_flags(true, false), Quadrant::Delegate);
        assert_eq!(Quadrant::from_flags(false, false), Quadrant::Eliminate);
    }

    #[test]
    fn classification() {
        let td = today();
        let mut t = task(1);
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::Eliminate);
        // Automatic urgency: due within N days (inclusive) or overdue.
        t.due = Some(td + Duration::days(2));
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::Delegate);
        assert_eq!(quadrant_of(&t, td, 1), Quadrant::Eliminate);
        t.due = Some(td - Duration::days(30));
        assert_eq!(quadrant_of(&t, td, 0), Quadrant::Delegate);
        t.due = Some(td);
        assert_eq!(quadrant_of(&t, td, 0), Quadrant::Delegate);
        // Manual urgency wins over the due date.
        t.urgent = Some(false);
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::Eliminate);
        t.urgent = Some(true);
        t.due = None;
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::Delegate);
        // Importance: the flag or High priority.
        t.important = true;
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::DoFirst);
        t.important = false;
        t.priority = Priority::High;
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::DoFirst);
        t.priority = Priority::Medium;
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::Delegate);
        t.urgent = None;
        t.important = true;
        assert_eq!(quadrant_of(&t, td, 2), Quadrant::Schedule);
    }

    #[test]
    fn move_into_always_lands_and_is_minimal() {
        let td = today();
        let dues = [None, Some(td - Duration::days(1)), Some(td), Some(td + Duration::days(1)), Some(td + Duration::days(9))];
        for q in Quadrant::ALL {
            for important in [false, true] {
                for priority in Priority::ALL {
                    for urgent in [None, Some(true), Some(false)] {
                        for due in dues {
                            for days in [0, 2] {
                                let mut t = task(1);
                                (t.important, t.priority, t.urgent, t.due) = (important, priority, urgent, due);
                                let was = quadrant_of(&t, td, days);
                                let before = t.clone();
                                let o = move_into(&mut t, q, td, days);
                                assert_eq!(quadrant_of(&t, td, days), q, "{before:?} -> {q:?}");
                                assert_eq!(o.changed, t != before);
                                if was == q {
                                    assert!(!o.changed, "no-op move changed {before:?}");
                                }
                                assert_eq!(o.lowered_priority, priority == Priority::High && !q.important());
                                // Nothing but the three Eisenhower fields is touched.
                                assert_eq!(t.due, before.due);
                                assert_eq!(t.title, before.title);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn move_keeps_matching_automatic_urgency() {
        let td = today();
        let mut t = task(1);
        t.due = Some(td + Duration::days(1)); // automatically urgent
        let o = move_into(&mut t, Quadrant::DoFirst, td, 2);
        assert!(o.changed);
        assert_eq!(t.urgent, None, "automatic urgency already matched");
        assert!(t.important);
        // Into Schedule: urgency must be overridden.
        move_into(&mut t, Quadrant::Schedule, td, 2);
        assert_eq!(t.urgent, Some(false));
        // An undated task moved to Schedule stays automatic (not urgent anyway),
        // so giving it a near due date later makes it urgent.
        let mut u = task(2);
        move_into(&mut u, Quadrant::Schedule, td, 2);
        assert_eq!(u.urgent, None);
        assert!(u.important);
        u.due = Some(td);
        assert_eq!(quadrant_of(&u, td, 2), Quadrant::DoFirst);
    }

    #[test]
    fn move_out_of_important_lowers_high_priority() {
        let td = today();
        let mut t = task(1);
        t.priority = Priority::High;
        t.important = true;
        let o = move_into(&mut t, Quadrant::Eliminate, td, 2);
        assert!(o.changed && o.lowered_priority);
        assert_eq!(t.priority, Priority::Medium);
        assert!(!t.important);
        // Moving a High-priority task within the important row keeps it High.
        let mut h = task(2);
        h.priority = Priority::High;
        let o = move_into(&mut h, Quadrant::DoFirst, td, 2);
        assert!(!o.lowered_priority);
        assert_eq!(h.priority, Priority::High);
        assert!(!h.important, "already important through its priority");
        assert_eq!(h.urgent, Some(true));
    }

    #[test]
    fn quadrant_sort_order() {
        let td = today();
        let now = noon();
        let mut overdue_low = task(1);
        overdue_low.due = Some(td - Duration::days(3));
        overdue_low.priority = Priority::Low;
        let mut overdue_time = task(2);
        overdue_time.due = Some(td);
        overdue_time.due_time = NaiveTime::from_hms_opt(9, 0, 0);
        let mut today_eod = task(3);
        today_eod.due = Some(td);
        let mut tomorrow_high = task(4);
        tomorrow_high.due = Some(td + Duration::days(1));
        tomorrow_high.priority = Priority::High;
        let mut tomorrow_none = task(5);
        tomorrow_none.due = Some(td + Duration::days(1));
        let mut undated_med = task(6);
        undated_med.priority = Priority::Medium;
        let undated_none = task(7);
        let mut done = task(8);
        done.due = Some(td - Duration::days(9));
        done.status = crate::model::Status::Done;

        let all = [&done, &undated_none, &tomorrow_none, &undated_med, &today_eod, &tomorrow_high, &overdue_time, &overdue_low];
        let mut v: Vec<&Task> = all.to_vec();
        v.sort_by(|a, b| cmp_in_quadrant(a, b, now));
        let ids: Vec<TaskId> = v.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn grouping_partitions_and_sorts() {
        let td = today();
        let mut a = task(1);
        a.important = true;
        a.due = Some(td + Duration::days(1));
        let mut b = task(2);
        b.important = true;
        b.due = Some(td);
        let mut c = task(3);
        c.important = true;
        let d_ = task(4);
        let mut e = task(5);
        e.urgent = Some(true);
        let tasks = [&a, &b, &c, &d_, &e];
        let g = group(&tasks, td, 2, noon());
        let ids = |v: &Vec<&Task>| v.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(&g[Quadrant::DoFirst.index()]), vec![2, 1]);
        assert_eq!(ids(&g[Quadrant::Schedule.index()]), vec![3]);
        assert_eq!(ids(&g[Quadrant::Delegate.index()]), vec![5]);
        assert_eq!(ids(&g[Quadrant::Eliminate.index()]), vec![4]);
        assert_eq!(g.iter().map(Vec::len).sum::<usize>(), tasks.len());
        let empty: [&Task; 0] = [];
        assert!(group(&empty, td, 2, noon()).iter().all(Vec::is_empty));
    }

    #[test]
    fn grid_geometry() {
        let grid = Rect::from_min_size(pos2(10.0, 20.0), vec2(610.0, 410.0));
        let r = quadrant_rects(grid);
        for q in &r {
            assert_eq!(q.size(), vec2(300.0, 200.0));
            assert!(grid.contains_rect(*q));
        }
        assert_eq!(r[0].min, grid.min);
        assert_eq!(r[1].left() - r[0].right(), GAP);
        assert_eq!(r[2].top() - r[0].bottom(), GAP);
        assert_eq!(r[3].max, grid.max);
        // Degenerate sizes never produce negative rects.
        for q in quadrant_rects(Rect::from_min_size(Pos2::ZERO, vec2(4.0, -3.0))) {
            assert!(q.width() >= 0.0 && q.height() >= 0.0);
        }
    }

    #[test]
    fn content_size_respects_minimums() {
        let min = vec2(AXIS_W + 2.0 * MIN_Q_W + GAP, AXIS_H + 2.0 * MIN_Q_H + GAP);
        assert_eq!(content_size(vec2(1200.0, 800.0)), vec2(1200.0, 800.0));
        assert_eq!(content_size(vec2(100.0, 50.0)), min);
        assert_eq!(content_size(vec2(f32::NAN, f32::NAN)), min);
        assert_eq!(content_size(vec2(1200.0, 10.0)), vec2(1200.0, min.y));
        // At the minimum, every quadrant gets its minimum size.
        let grid = Rect::from_min_max(pos2(AXIS_W, AXIS_H), min.to_pos2());
        for q in quadrant_rects(grid) {
            assert_eq!(q.size(), vec2(MIN_Q_W, MIN_Q_H));
        }
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    use crate::views::kanban::harness::Harness;
    use egui::{Key, PointerButton};

    fn row_id(t: TaskId) -> Id {
        Id::new(("matrix_row", t))
    }

    fn zone_id(q: Quadrant) -> Id {
        Id::new(("matrix_zone", q))
    }

    /// One task per quadrant in a single list.
    fn setup() -> (Harness, [TaskId; 4]) {
        let mut h = Harness::new("matrix", show);
        let l = h.st.store.inbox_id();
        h.st.selection = Selection::List(l);
        let s = &mut h.st.store;
        let do_first = s.add_task(l, "do first task");
        let schedule = s.add_task(l, "schedule task");
        let delegate = s.add_task(l, "delegate task");
        let eliminate = s.add_task(l, "eliminate task");
        for (id, urgent, important) in [(do_first, true, true), (schedule, false, true), (delegate, true, false)] {
            let t = s.task_mut(id).unwrap();
            t.urgent = Some(urgent);
            t.important = important;
        }
        h.settle();
        (h, [do_first, schedule, delegate, eliminate])
    }

    fn quadrant(h: &Harness, id: TaskId) -> Quadrant {
        quadrant_of(h.st.store.task(id).unwrap(), h.st.today, h.st.settings.auto_urgent_days)
    }

    #[test]
    fn renders_quadrants_and_axes() {
        let (h, ids) = setup();
        for q in Quadrant::ALL {
            assert!(h.shows(q.title()), "{q:?}");
            assert!(h.shows(q.subtitle()), "{q:?}");
            assert!(h.has_widget(zone_id(q)));
        }
        for label in ["URGENT", "NOT URGENT", "IMPORTANT", "NOT IMPORTANT", "ℹ"] {
            assert!(h.shows(label), "{label}");
        }
        for (id, q) in ids.iter().zip(Quadrant::ALL) {
            assert!(h.has_widget(row_id(*id)));
            assert_eq!(quadrant(&h, *id), q);
            // The row sits inside its quadrant.
            assert!(h.rect(zone_id(q)).contains_rect(h.rect(row_id(*id))));
        }
    }

    #[test]
    fn rendering_never_marks_the_store_dirty() {
        let (mut h, _) = setup();
        h.st.store.dirty = false;
        h.st.settings_dirty = false;
        h.frames(4);
        assert!(!h.st.store.dirty);
        assert!(!h.st.settings_dirty);
    }

    #[test]
    fn drag_between_quadrants() {
        let (mut h, [_, schedule, _, eliminate]) = setup();
        let from = h.rect(row_id(eliminate)).center();
        let to = h.rect(zone_id(Quadrant::DoFirst)).center();
        h.drag(from, to);
        let t = h.st.store.task(eliminate).unwrap();
        assert!(t.important);
        assert_eq!(t.urgent, Some(true));
        assert_eq!(quadrant(&h, eliminate), Quadrant::DoFirst);
        // Schedule -> Delegate.
        let from = h.rect(row_id(schedule)).center();
        let to = h.rect(zone_id(Quadrant::Delegate)).center();
        h.drag(from, to);
        assert_eq!(quadrant(&h, schedule), Quadrant::Delegate);
    }

    #[test]
    fn dragging_high_priority_out_of_important_lowers_it() {
        let (mut h, [do_first, ..]) = setup();
        {
            let t = h.st.store.task_mut(do_first).unwrap();
            t.priority = Priority::High;
            t.important = false;
        }
        h.settle();
        let from = h.rect(row_id(do_first)).center();
        let to = h.rect(zone_id(Quadrant::Eliminate)).center();
        h.drag(from, to);
        let t = h.st.store.task(do_first).unwrap();
        assert_eq!(t.priority, Priority::Medium);
        assert_eq!(quadrant(&h, do_first), Quadrant::Eliminate);
        assert!(h.st.toasts.iter().any(|t| t.text.contains("Priority lowered")));
    }

    #[test]
    fn drop_on_own_quadrant_changes_nothing() {
        let (mut h, [do_first, ..]) = setup();
        h.st.store.dirty = false;
        let from = h.rect(row_id(do_first)).center();
        let to = h.rect(zone_id(Quadrant::DoFirst)).center();
        h.drag(from, to);
        assert!(!h.st.store.dirty);
    }

    #[test]
    fn click_selects_and_checkbox_toggles() {
        let (mut h, [do_first, schedule, ..]) = setup();
        let r = h.rect(row_id(do_first));
        h.click(r.center(), PointerButton::Primary);
        assert_eq!(h.st.selected_task, Some(do_first));
        let r = h.rect(row_id(schedule));
        h.click(pos2(r.left() + ROW_PAD_X + CHECK_R, r.center().y), PointerButton::Primary);
        assert!(h.st.store.task(schedule).unwrap().is_done());
        assert_eq!(h.st.selected_task, Some(do_first));
        // Completed tasks disappear unless "show completed" is on…
        assert!(!h.has_widget(row_id(schedule)) || !h.shows("schedule task"));
        h.st.settings.show_completed = true;
        h.settle();
        assert!(h.shows("schedule task"));
    }

    #[test]
    fn inline_add_creates_in_quadrant_and_stays_focused() {
        let (mut h, _) = setup();
        let field = h.rect(Id::new(("matrix_add", Quadrant::Delegate)));
        h.click(field.center(), PointerButton::Primary);
        h.type_text("reply to email");
        h.key(Key::Enter);
        h.frames(1);
        let find = |h: &Harness, title: &str| h.st.store.tasks.iter().find(|t| t.title == title).map(|t| t.id);
        let id = find(&h, "reply to email").expect("created");
        assert_eq!(quadrant(&h, id), Quadrant::Delegate);
        assert_eq!(h.st.store.task(id).unwrap().urgent, Some(true));
        // Focus stays in the field for the next task.
        h.type_text("book rooms");
        h.key(Key::Enter);
        h.frames(1);
        let id2 = find(&h, "book rooms").expect("second task");
        assert_eq!(quadrant(&h, id2), Quadrant::Delegate);
        // Esc clears without creating.
        h.type_text("never mind");
        h.key(Key::Escape);
        h.frames(1);
        assert!(find(&h, "never mind").is_none());
        // Schedule: important, automatic urgency kept (no due date).
        let field = h.rect(Id::new(("matrix_add", Quadrant::Schedule)));
        h.click(field.center(), PointerButton::Primary);
        h.type_text("study chapter 4");
        h.key(Key::Enter);
        h.frames(1);
        let id3 = find(&h, "study chapter 4").expect("third task");
        let t = h.st.store.task(id3).unwrap();
        assert!(t.important);
        assert_eq!(t.urgent, None);
    }

    #[test]
    fn context_menu_sets_urgency() {
        let (mut h, [_, _, _, eliminate]) = setup();
        let r = h.rect(row_id(eliminate));
        h.click(r.center(), PointerButton::Secondary);
        assert!(egui::Popup::is_any_open(&h.ctx));
        assert!(h.shows("Automatic (not urgent now)"));
        assert!(h.shows("✔  Complete"));
        let p = h.text_pos("Urgent").expect("Urgent item");
        h.click(p, PointerButton::Primary);
        assert_eq!(h.st.store.task(eliminate).unwrap().urgent, Some(true));
        assert_eq!(quadrant(&h, eliminate), Quadrant::Delegate);
        assert!(!egui::Popup::is_any_open(&h.ctx));
        // Manual urgency is flagged on the row.
        assert!(h.shows("📌"));
    }

    #[test]
    fn long_quadrants_only_lay_out_visible_rows() {
        let mut h = Harness::new("matrix-virt", show);
        let l = h.st.store.inbox_id();
        h.st.selection = Selection::List(l);
        let ids: Vec<TaskId> = (0..300).map(|i| h.st.store.add_task(l, &format!("row {i}"))).collect();
        h.settle();
        assert!(h.has_widget(row_id(ids[0])));
        assert!(!h.has_widget(row_id(ids[299])));
        assert!(h.shows("row 0"));
        assert!(!h.shows("row 299"));
        assert!(h.shows("300"));
    }

    #[test]
    fn urgency_days_follow_settings() {
        let (mut h, [.., eliminate]) = setup();
        let today = h.st.today;
        h.st.store.task_mut(eliminate).unwrap().due = Some(today + chrono::Duration::days(3));
        h.st.settings.auto_urgent_days = 2;
        h.settle();
        assert_eq!(quadrant(&h, eliminate), Quadrant::Eliminate);
        assert!(h.rect(zone_id(Quadrant::Eliminate)).contains_rect(h.rect(row_id(eliminate))));
        h.st.settings.auto_urgent_days = 3;
        h.settle();
        assert!(h.rect(zone_id(Quadrant::Delegate)).contains_rect(h.rect(row_id(eliminate))));
    }
}
