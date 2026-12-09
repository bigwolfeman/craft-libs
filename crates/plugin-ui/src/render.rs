//! egui renderer for a [`WidgetTree`].
//!
//! [`show`] draws the tree and updates it in place with what the user did, so a text box keeps the
//! typed text while the plugin works on its reply. It also returns one [`UiEvent`] per change. The
//! host forwards each event to the plugin as a `panel` `action` invocation. When the plugin answers
//! with a new tree, the host replaces this one.

use std::collections::BTreeMap;

use craft_ui::contract::{Bind, Entry, Show as _};
use craft_ui::pickers::Select;
use egui::{DragValue, ScrollArea, Slider, Ui};
use serde_json::{Number, Value, json};

use crate::tree::{DEFAULT_IMAGE_SIZE, ParamDef, ParamType, Widget, WidgetTree, param_event_id};

/// Height of a `list` widget before it scrolls.
const LIST_MAX_HEIGHT: f32 = 200.0;

/// Where the renderer gets the pixels of an `image` widget or a tile. The app implements it per
/// plugin: a ticket only means something together with the plugin that sent the request, so a
/// plugin cannot show another plugin's images.
pub trait ImageSource {
    /// The texture for `request`, or none while it loads or when it failed.
    fn texture(&self, request: u64) -> Option<egui::load::SizedTexture>;
}

/// An [`ImageSource`] with no images. Every image draws as an empty frame.
pub struct NoImages;

impl ImageSource for NoImages {
    fn texture(&self, _request: u64) -> Option<egui::load::SizedTexture> {
        None
    }
}

/// One user action. `widget_id` is the widget's `id`, or `"<form id>.<param name>"` for an edit
/// inside a `param_form`.
#[derive(Clone, Debug, PartialEq)]
pub struct UiEvent {
    pub widget_id: String,
    /// Button: null. Checkbox: bool. Slider, number: number. Text, dropdown: string. Color:
    /// `[r, g, b, a]`. List: selected index.
    pub value: Value,
}

/// Draw `tree` into `ui`. Returns the events caused this frame, in draw order. Images draw as
/// empty frames; use [`show_with_images`] to give them pixels.
pub fn show(ui: &mut Ui, tree: &mut WidgetTree) -> Vec<UiEvent> {
    show_with_images(ui, tree, &NoImages)
}

/// Draw `tree` into `ui`, taking `image` and `tiles` pixels from `images`.
pub fn show_with_images(ui: &mut Ui, tree: &mut WidgetTree, images: &dyn ImageSource) -> Vec<UiEvent> {
    let mut events = Vec::new();
    draw(ui, &mut tree.root, &mut events, images);
    events
}

fn emit(events: &mut Vec<UiEvent>, widget_id: &str, value: Value) {
    events.push(UiEvent { widget_id: widget_id.to_owned(), value });
}

fn num(v: f64) -> Value {
    // Validation and `edit_f64` keep every value finite, so this never yields null.
    Number::from_f64(v).map_or(Value::Null, Value::Number)
}

/// Keep a number the user typed only if it is finite. Returns true when the value changed.
fn edit_f64(value: &mut f64, edit: impl FnOnce(&mut f64) -> bool) -> bool {
    let before = *value;
    let changed = edit(value);
    if !value.is_finite() {
        *value = before;
        return false;
    }
    changed
}

fn draw(ui: &mut Ui, w: &mut Widget, events: &mut Vec<UiEvent>, images: &dyn ImageSource) {
    let id = w.id().to_owned();
    ui.push_id(&id, |ui| match w {
        Widget::Column { children, .. } => {
            ui.vertical(|ui| children.iter_mut().for_each(|c| draw(ui, c, events, images)));
        }
        Widget::Row { children, .. } => {
            ui.horizontal_wrapped(|ui| children.iter_mut().for_each(|c| draw(ui, c, events, images)));
        }
        Widget::Group { title, children, .. } => {
            ui.group(|ui| {
                ui.vertical(|ui| {
                    ui.strong(title.as_str());
                    children.iter_mut().for_each(|c| draw(ui, c, events, images));
                });
            });
        }
        Widget::Label { text, .. } => {
            ui.label(text.as_str());
        }
        Widget::Button { label, .. } => {
            if ui.button(label.as_str()).clicked() {
                emit(events, &id, Value::Null);
            }
        }
        Widget::Checkbox { label, value, .. } => {
            if ui.checkbox(value, label.as_str()).changed() {
                emit(events, &id, json!(*value));
            }
        }
        Widget::Slider { min, max, value, step, .. } => {
            if min < max {
                let mut s = Slider::new(value, *min..=*max);
                if let Some(step) = step {
                    s = s.step_by(*step);
                }
                // The slider's own drag keeps the value inside min..=max and finite.
                if ui.add(s).accessible_name(&id).changed() {
                    emit(events, &id, num(*value));
                }
            } else {
                ui.add_enabled(false, Slider::new(value, *min..=*max)).accessible_name(&id);
            }
        }
        Widget::Number { value, min, max, .. } => {
            let range = min.unwrap_or(f64::MIN)..=max.unwrap_or(f64::MAX);
            if edit_f64(value, |v| ui.add(DragValue::new(v).range(range)).accessible_name(&id).changed()) {
                emit(events, &id, num(*value));
            }
        }
        Widget::Text { value, multiline, .. } => {
            let r = if *multiline { ui.text_edit_multiline(value) } else { ui.text_edit_singleline(value) };
            let r = r.accessible_name(&id);
            if r.changed() {
                emit(events, &id, json!(value));
            }
        }
        Widget::Dropdown { options, value, .. } => {
            if let Some(pick) = combo(ui, &id, options, value) {
                *value = pick.clone();
                emit(events, &id, json!(pick));
            }
        }
        Widget::Color { rgba, .. } => {
            if ui.color_edit_button_rgba_unmultiplied(rgba).changed() {
                emit(events, &id, json!(rgba));
            }
        }
        Widget::List { items, selected, .. } => {
            ScrollArea::vertical().max_height(LIST_MAX_HEIGHT).show(ui, |ui| {
                for (i, item) in items.iter().enumerate() {
                    if ui.selectable_label(*selected == Some(i), item.as_str()).clicked() && *selected != Some(i) {
                        *selected = Some(i);
                        emit(events, &id, json!(i));
                    }
                }
            });
        }
        Widget::Progress { value, .. } => {
            ui.add(egui::ProgressBar::new(*value as f32).show_percentage());
        }
        Widget::Separator { .. } => {
            ui.separator();
        }
        Widget::Image { request, size, caption, .. } => {
            let edge = size.unwrap_or(DEFAULT_IMAGE_SIZE);
            let r = image_box(ui, images.texture(*request), edge, caption.as_deref(), None, false);
            if r.accessible_name(caption.as_deref().unwrap_or(&id)).clicked() {
                emit(events, &id, Value::Null);
            }
        }
        Widget::Tiles { items, size, selected, .. } => {
            let edge = size.unwrap_or(DEFAULT_IMAGE_SIZE);
            ui.horizontal_wrapped(|ui| {
                for (i, tile) in items.iter().enumerate() {
                    ui.push_id(i, |ui| {
                        let texture = tile.image.and_then(|t| images.texture(t));
                        let caption = (!tile.caption.is_empty()).then_some(tile.caption.as_str());
                        let name = caption.map_or_else(|| format!("{id} {i}"), str::to_owned);
                        let r = image_box(ui, texture, edge, caption, tile.badge.as_deref(), *selected == Some(i));
                        if r.accessible_name(&name).clicked() && *selected != Some(i) {
                            *selected = Some(i);
                            emit(events, &id, json!(i));
                        }
                    });
                }
            });
        }
        Widget::ParamForm { schema, values, .. } => param_form(ui, &id, schema, values, events),
    });
}

/// A square of `edge` points: the texture fitted inside, else an empty frame. Draws `badge` in the
/// top right corner, a ring when `selected`, and `caption` in one line below. The caption is painted,
/// not a label, so assistive tools read it once, as the name the caller gives the response.
fn image_box(
    ui: &mut Ui,
    texture: Option<egui::load::SizedTexture>,
    edge: f32,
    caption: Option<&str>,
    badge: Option<&str>,
    selected: bool,
) -> egui::Response {
    let body = egui::TextStyle::Body.resolve(ui.style());
    let line = if caption.is_some() { ui.fonts_mut(|f| f.row_height(&body)) + 2.0 } else { 0.0 };
    let (outer, response) = ui.allocate_exact_size(egui::vec2(edge, edge + line), egui::Sense::click());
    let rect = egui::Rect::from_min_size(outer.min, egui::vec2(edge, edge));
    if ui.is_rect_visible(outer) {
        let visuals = ui.visuals();
        if let Some(c) = caption {
            let mut job = egui::text::LayoutJob::simple_singleline(c.to_owned(), body, visuals.text_color());
            job.wrap = egui::text::TextWrapping::truncate_at_width(edge);
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            ui.painter_at(outer).galley(egui::pos2(outer.left(), rect.bottom() + 2.0), galley, visuals.text_color());
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, visuals.extreme_bg_color);
        if let Some(t) = texture {
            let fit = if t.size.x > 0.0 && t.size.y > 0.0 { (edge / t.size.x).min(edge / t.size.y) } else { 0.0 };
            let shown = egui::Rect::from_center_size(rect.center(), t.size * fit);
            painter.image(t.id, shown, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        }
        if let Some(b) = badge {
            let font = egui::TextStyle::Small.resolve(ui.style());
            let galley = painter.layout_no_wrap(b.to_owned(), font, visuals.strong_text_color());
            let pad = egui::vec2(4.0, 2.0);
            let at = egui::Rect::from_min_size(
                egui::pos2(rect.right() - galley.size().x - 2.0 * pad.x - 2.0, rect.top() + 2.0),
                galley.size() + 2.0 * pad,
            );
            painter.rect_filled(at, 3.0, visuals.window_fill);
            painter.galley(at.min + pad, galley, visuals.strong_text_color());
        }
        let stroke = if selected {
            visuals.selection.stroke
        } else if response.hovered() {
            visuals.widgets.hovered.bg_stroke
        } else {
            visuals.widgets.noninteractive.bg_stroke
        };
        painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Inside);
    }
    response
}

/// A select over `options`. `name` is the field's accessible name. Returns the newly picked option.
fn combo(ui: &mut Ui, name: &str, options: &[String], current: &str) -> Option<String> {
    let entries: Vec<Entry<String>> = options.iter().map(|opt| Entry::new(opt.clone(), opt.clone())).collect();
    let shown = Select::new(name.to_owned(), Bind::given(current.to_owned()), &entries).show(ui);
    shown.value().filter(|picked| picked.as_str() != current).cloned()
}

/// The value shown for a parameter: the current value, else the schema default, else a neutral one.
fn current_value(def: &ParamDef, values: &BTreeMap<String, Value>, name: &str) -> Value {
    if let Some(v) = values.get(name).or(def.default.as_ref()) {
        return v.clone();
    }
    match def.kind {
        ParamType::Number | ParamType::Angle => num(def.min.unwrap_or(0.0).max(0.0).min(def.max.unwrap_or(f64::MAX))),
        ParamType::Int => num(def.min.unwrap_or(0.0).max(0.0).min(def.max.unwrap_or(f64::MAX)).ceil()),
        ParamType::Bool => json!(false),
        ParamType::Choice => json!(def.options.first().cloned().unwrap_or_default()),
        ParamType::Text => json!(""),
        ParamType::Color => json!([0.0, 0.0, 0.0, 1.0]),
        ParamType::Point2 | ParamType::Point3 | ParamType::Layer | ParamType::File | ParamType::Json => Value::Null,
    }
}

fn param_form(ui: &mut Ui, form_id: &str, schema: &BTreeMap<String, ParamDef>, values: &mut BTreeMap<String, Value>, events: &mut Vec<UiEvent>) {
    // Group order: ungrouped params first, then groups by name; names sort inside each.
    let mut order: Vec<(&String, &ParamDef)> = schema.iter().collect();
    order.sort_by(|a, b| (a.1.group.as_deref(), a.0).cmp(&(b.1.group.as_deref(), b.0)));
    let mut last_group: Option<Option<&str>> = None;
    egui::Grid::new(form_id).num_columns(2).show(ui, |ui| {
        for (name, def) in order {
            if last_group != Some(def.group.as_deref()) {
                last_group = Some(def.group.as_deref());
                if let Some(g) = &def.group {
                    ui.strong(g.as_str());
                    ui.end_row();
                }
            }
            let title = def.label.as_deref().unwrap_or(name);
            // A bool carries its title on the checkbox so assistive tools read it. Other editors
            // point at the title label.
            let title_id = if def.kind == ParamType::Bool {
                ui.label("");
                None
            } else {
                Some(ui.label(title).id)
            };
            let cur = current_value(def, values, name);
            if let Some(new) = edit_param(ui, name, title, title_id, def, &cur) {
                emit(events, &param_event_id(form_id, name), new.clone());
                values.insert(name.clone(), new);
            }
            ui.end_row();
        }
    });
}

/// Draw the editor for one parameter. Returns the new value when the user changed it.
fn edit_param(ui: &mut Ui, name: &str, title: &str, title_id: Option<egui::Id>, def: &ParamDef, cur: &Value) -> Option<Value> {
    let tag = |r: egui::Response| match title_id {
        Some(id) => r.labelled_by(id),
        None => r,
    };
    match def.kind {
        ParamType::Number | ParamType::Angle | ParamType::Int => {
            let mut v = cur.as_f64().unwrap_or(0.0);
            let is_int = def.kind == ParamType::Int;
            let range = def.min.unwrap_or(f64::MIN)..=def.max.unwrap_or(f64::MAX);
            let changed = edit_f64(&mut v, |v| {
                let mut dv = DragValue::new(v).range(range);
                if is_int {
                    dv = dv.speed(1.0).fixed_decimals(0);
                } else if let Some(d) = def.decimals {
                    dv = dv.fixed_decimals(d as usize);
                }
                if def.kind == ParamType::Angle {
                    dv = dv.suffix(" deg");
                }
                tag(ui.add(dv)).changed()
            });
            changed.then(|| num(if is_int { v.round() } else { v }))
        }
        ParamType::Bool => {
            let mut b = cur.as_bool().unwrap_or(false);
            ui.checkbox(&mut b, title).changed().then(|| json!(b))
        }
        ParamType::Choice => {
            let current = cur.as_str().unwrap_or("");
            combo(ui, name, &def.options, current).map(|p| json!(p))
        }
        ParamType::Text => {
            let mut s = cur.as_str().unwrap_or("").to_owned();
            tag(ui.text_edit_singleline(&mut s)).changed().then(|| json!(s))
        }
        ParamType::Color => {
            let mut c = color_of(cur);
            tag(ui.color_edit_button_rgba_unmultiplied(&mut c)).changed().then(|| json!(c))
        }
        ParamType::Point2 | ParamType::Point3 | ParamType::Layer | ParamType::File | ParamType::Json => {
            ui.weak(format!("{} (not editable here)", if cur.is_null() { "-".to_owned() } else { cur.to_string() }));
            None
        }
    }
}

fn color_of(v: &Value) -> [f32; 4] {
    let mut out = [0.0, 0.0, 0.0, 1.0];
    if let Some(a) = v.as_array() {
        for (slot, c) in out.iter_mut().zip(a) {
            *slot = c.as_f64().map_or(*slot, |c| c as f32);
        }
    }
    out
}
