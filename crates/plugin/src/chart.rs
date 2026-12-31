// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin's buttons on the chart, the "what to show" panel and the Weather
//! panel's list of saved models. Pure functions of the saved forecasts and the
//! [`View`]; `plugin.rs` gathers both and hands the results to the app.

use crate::datasets::{self, DatasetIndex};
use crate::download;
use crate::grids::Quantity;
use crate::offers::PANEL;
use crate::panel;
use crate::view::{Field, Group, Pick, View};
use dhruva_plugin_sdk::prelude::*;

/// The "what to show" panel.
pub const WHAT: &str = "what";
/// The "Get forecast" panel.
pub const GET: &str = "get";
/// The Get form for the place on screen (see `PanelState::as_here`).
pub const HERE: &str = "here";
/// A forecast is shown in the caution colour once its run is older.
const OLD_AFTER_MS: u64 = 24 * 3_600_000;
/// The most characters of a name on a button (40 is the app's limit).
const NAME_MAX: usize = 30;

const GROUPS: [(Group, &str, &str); 6] = [
    (Group::Wind, "wind", "Wind"),
    (Group::Gusts, "gusts", "Gusts"),
    (Group::Waves, "waves", "Waves"),
    (Group::Rain, "rain", "Rain"),
    (Group::Pressure, "pressure", "Pressure"),
    (Group::Current, "current", "Current"),
];

/// What a press in a pick panel asks of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// Only the panel changed.
    Redraw,
    /// The view changed: keep it, and draw it.
    Changed,
    /// Current was picked and no current model is saved.
    GetCurrent,
    Open(&'static str),
    /// Update this dataset.
    Update(String),
    /// Delete these datasets (all of one model).
    Delete(Vec<String>),
}

/// The fields of the saved forecasts, without ids: enough to choose by, also
/// before they have reached the engine.
pub fn saved_fields(saved: &[DatasetIndex]) -> Vec<Field> {
    saved
        .iter()
        .flat_map(|d| {
            d.fields.iter().map(|f| Field {
                id: String::new(),
                source: d.source.clone(),
                run_ms: d.run_ms,
                quantity: f.quantity,
            })
        })
        .collect()
}

/// "GFS", or the file's name.
fn name_of(d: &DatasetIndex) -> String {
    let name = d
        .model
        .as_deref()
        .and_then(|m| download::catalogue().get(m))
        .map_or_else(|| d.name.clone(), |m| m.short.clone());
    name.chars().take(NAME_MAX).collect()
}

/// How many saved forecasts a source has: Delete takes them all.
fn areas_of(saved: &[DatasetIndex], source: &str) -> usize {
    let mine = || saved.iter().filter(move |d| d.source == source);
    // One that a newer one has all of is not an area of its own.
    mine()
        .filter(|d| {
            !mine()
                .any(|n| (n.run_ms, n.saved_ms) > (d.run_ms, d.saved_ms) && datasets::covers(n, d))
        })
        .count()
}

/// The newest saved run of a source.
fn newest<'a>(saved: &'a [DatasetIndex], source: &str) -> Option<&'a DatasetIndex> {
    saved
        .iter()
        .filter(|d| d.source == source)
        .max_by_key(|d| (d.run_ms, d.saved_ms))
}

/// The oldest run of a source that still draws somewhere: its last step is
/// not past and no newer one has all of it. The age and Update go by this, so
/// an old forecast never looks fresh.
fn oldest_drawn<'a>(
    saved: &'a [DatasetIndex],
    source: &str,
    now_ms: i64,
) -> Option<&'a DatasetIndex> {
    let mine = || saved.iter().filter(move |d| d.source == source);
    mine()
        .filter(|d| d.fields.iter().any(|f| f.last_ms >= now_ms))
        .filter(|d| {
            !mine()
                .any(|n| (n.run_ms, n.saved_ms) > (d.run_ms, d.saved_ms) && datasets::covers(n, d))
        })
        .min_by_key(|d| (d.run_ms, d.saved_ms))
        .or_else(|| newest(saved, source))
}

/// The run of the forecast on show: the model on the chart, by its oldest run
/// still drawn, as its button says. `None` when nothing is shown or a file
/// does not say when it was made.
pub fn shown_run_ms(view: &View, saved: &[DatasetIndex], now_ms: i64) -> Option<i64> {
    let source = view.source.as_deref()?;
    let run_ms = oldest_drawn(saved, source, now_ms)?.run_ms;
    (run_ms > 0).then_some(run_ms)
}

fn last_step(saved: &[DatasetIndex], source: &str) -> Option<i64> {
    saved
        .iter()
        .filter(|d| d.source == source)
        .flat_map(|d| d.fields.iter().map(|f| f.last_ms))
        .max()
}

/// The models with no data left now, by source.
pub fn ended_sources(saved: &[DatasetIndex], now_ms: i64) -> Vec<String> {
    let mut v: Vec<String> = saved
        .iter()
        .map(|d| d.source.clone())
        .filter(|s| last_step(saved, s).is_some_and(|t| t < now_ms))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The app refuses a whole panel for a cell with more ids than this
/// (the protocol's `MAX_FIELD_HERE_IDS`).
const MAX_HERE: usize = 8;

/// The ids of a source's fields of one quantity, newest run first. Past the
/// app's limit the oldest runs give no value "here".
fn ids_of(fields: &[Field], source: &str, quantity: Quantity) -> Vec<String> {
    let mut v: Vec<&Field> = fields
        .iter()
        .filter(|f| f.source == source && f.quantity == quantity)
        .collect();
    v.sort_by(|a, b| (b.run_ms, &a.id).cmp(&(a.run_ms, &b.id)));
    v.into_iter().take(MAX_HERE).map(|f| f.id.clone()).collect()
}

fn here(ids: Vec<String>) -> Option<Cell> {
    (!ids.is_empty()).then_some(Cell::FieldHere(ids))
}

fn text(t: impl Into<String>) -> Cell {
    Cell::Text(t.into())
}

/// How old a forecast is. A file may not say when it was made.
fn age_cell(run_ms: i64) -> Cell {
    if run_ms > 0 {
        age(run_ms)
    } else {
        text(panel::text::NO_AGE)
    }
}

fn age(run_ms: i64) -> Cell {
    Cell::Age(Age {
        since_ms: run_ms,
        old_after_ms: Some(OLD_AFTER_MS),
    })
}

fn group_name(g: Group) -> &'static str {
    GROUPS.iter().find(|x| x.0 == g).map_or("Wind", |x| x.2)
}

/// The buttons on the chart: none with nothing to show.
pub fn buttons(view: &View, saved: &[DatasetIndex], now_ms: i64) -> Vec<ChartButton> {
    let Some(shown) = view
        .source
        .as_deref()
        .and_then(|s| oldest_drawn(saved, s, now_ms))
    else {
        return Vec::new();
    };
    let button = |id: &str, label: Vec<Cell>, opens: &str| ChartButton {
        id: id.to_string(),
        label,
        level: Level::Info,
        opens: Some(opens.to_string()),
        outside_only: false,
    };
    let mut get = button("get-here", vec![text("No forecast here. Get one")], HERE);
    get.outside_only = true;
    vec![
        button("what", vec![text(group_name(view.group))], WHAT),
        button(
            "which",
            vec![text(name_of(shown)), age_cell(shown.run_ms)],
            PANEL,
        ),
        get,
    ]
}

fn node(id: &str, kind: UiKind, children: Vec<Node>) -> Node {
    Node::new(id, kind, children)
}

fn button_node(id: &str, label: impl Into<String>, style: ButtonStyle) -> Node {
    node(
        id,
        UiKind::Button(UiButton {
            label: label.into(),
            style,
        }),
        vec![],
    )
}

/// "What to show": each quantity with its value here, the wind's look and
/// the pressure lines.
pub fn what_panel(view: &View, saved: &[DatasetIndex], fields: &[Field]) -> Node {
    let shown = view.source.as_deref().unwrap_or_default();
    let choices = saved_fields(saved);
    let saved_current = choices.iter().any(|f| f.quantity == Quantity::Current);
    let rows = GROUPS
        .iter()
        .map(|(g, id, title)| {
            // Current comes from its own models.
            let mut from = view.clone();
            let ids = match from.pick(*g, &choices) {
                Pick::Shown => ids_of(fields, from.source.as_deref().unwrap_or(shown), g.main()),
                Pick::GetOne => Vec::new(),
            };
            UiRow {
                id: (*id).to_string(),
                title: (*title).to_string(),
                detail: Vec::new(),
                // Currents come from their own models: offer to get one.
                value: here(ids)
                    .or_else(|| (*g == Group::Current && !saved_current).then(|| text("Get one"))),
                level: Level::Info,
            }
        })
        .collect();
    let selected = GROUPS
        .iter()
        .find(|x| x.0 == view.group)
        .map(|x| x.1.to_string());
    let mut kids = vec![node(
        "groups",
        UiKind::Rows(UiRows {
            label: String::new(),
            rows,
            selected,
        }),
        vec![],
    )];
    // Only what applies to what is shown.
    if view.group == Group::Wind {
        kids.push(node(
            "wind-look",
            UiKind::Choice(UiChoice {
                label: "Show wind as".to_string(),
                options: vec!["Barbs".to_string(), "Colours and barbs".to_string()],
                selected: u32::from(!view.wind_barbs),
            }),
            vec![],
        ));
    }
    if !matches!(view.group, Group::Pressure | Group::Current) {
        kids.push(node(
            "lines",
            UiKind::Toggle(UiToggle {
                label: "Add pressure lines".to_string(),
                on: view.pressure_lines,
            }),
            vec![],
        ));
    }
    node("root", UiKind::Column, kids)
}

/// The Weather panel with something saved: one row a model, then Update, Get
/// another and Delete. `messages` is what the last job said and what there is
/// to say about storage.
pub fn weather_panel(
    view: &View,
    saved: &[DatasetIndex],
    fields: &[Field],
    now_ms: i64,
    delete_ask: bool,
    busy: bool,
    messages: Vec<Node>,
) -> Node {
    let mut models: Vec<&DatasetIndex> = Vec::new();
    for d in saved {
        if !models.iter().any(|m| m.source == d.source) {
            models.extend(oldest_drawn(saved, &d.source, now_ms));
        }
    }
    models.sort_by(|a, b| (b.run_ms, &a.source).cmp(&(a.run_ms, &b.source)));
    let rows = models
        .iter()
        .map(|d| {
            let until = last_step(saved, &d.source).unwrap_or(d.run_ms);
            let ended = until < now_ms;
            let mut wind = ids_of(fields, &d.source, Quantity::Wind);
            if wind.is_empty() {
                wind = ids_of(fields, &d.source, Quantity::Current);
            }
            let detail = if ended {
                vec![text("Forecast ended"), Cell::Time(until)]
            } else {
                let mut detail = vec![age_cell(d.run_ms), text("ends"), Cell::Time(until)];
                let areas = areas_of(saved, &d.source);
                if areas > 1 {
                    detail.push(text(format!("{areas} areas")));
                }
                detail
            };
            UiRow {
                id: d.source.clone(),
                title: name_of(d),
                detail,
                value: here(wind).filter(|_| !ended),
                level: if ended { Level::Warning } else { Level::Info },
            }
        })
        .collect();
    let mut kids = messages;
    kids.push(node(
        "models",
        UiKind::Rows(UiRows {
            label: String::new(),
            rows,
            selected: view.source.clone(),
        }),
        vec![],
    ));
    let shown = view
        .source
        .as_deref()
        .and_then(|s| oldest_drawn(saved, s, now_ms));
    // One job at a time.
    let when_free = |n: Node| {
        if busy { n.off(panel::text::BUSY) } else { n }
    };
    let mut actions = Vec::new();
    if let Some(d) = shown.filter(|d| d.model.is_some() && d.request.is_some()) {
        actions.push(when_free(button_node(
            "update",
            format!("{} {}", panel::text::UPDATE, name_of(d)),
            ButtonStyle::Primary,
        )));
    }
    actions.push(button_node(
        panel::ids::GET_ANOTHER,
        panel::text::GET_ANOTHER,
        ButtonStyle::Normal,
    ));
    kids.push(node("actions", UiKind::Row, actions));
    let line = |id: &str, words: String, style: TextStyle| {
        node(id, UiKind::Text(UiText { text: words, style }), vec![])
    };
    if let Some(d) = shown {
        if delete_ask {
            let ask = match areas_of(saved, &d.source) {
                1 => format!("{} {}?", panel::text::DELETE, name_of(d)),
                n => format!("{} {}, {n} areas?", panel::text::DELETE, name_of(d)),
            };
            kids.push(line("delete-ask", ask, TextStyle::Body));
            // A file the person opened is not from the internet.
            if d.model.is_some() && d.hash.is_empty() {
                let why = panel::text::DELETE_WHY.to_string();
                kids.push(line("delete-why", why, TextStyle::Caption));
            }
            kids.push(node(
                "delete-row",
                UiKind::Row,
                vec![
                    when_free(button_node(
                        "delete-yes",
                        panel::text::DELETE,
                        ButtonStyle::Danger,
                    )),
                    button_node("delete-no", panel::text::KEEP, ButtonStyle::Normal),
                ],
            ));
        } else {
            let delete = button_node(
                "delete",
                format!("{} {}", panel::text::DELETE, name_of(d)),
                ButtonStyle::Danger,
            );
            kids.push(when_free(delete));
        }
    }
    node("root", UiKind::Column, kids)
}

/// A press or a pick in the What or Weather panel.
#[allow(clippy::too_many_arguments)] // What a press may read or change.
pub fn handle(
    panel: &str,
    id: &str,
    action: &UiAction,
    view: &mut View,
    saved: &[DatasetIndex],
    fields: &[Field],
    now_ms: i64,
    delete_asking: &mut bool,
) -> Outcome {
    let press = matches!(action, UiAction::Press);
    let shown = view.source.clone().unwrap_or_default();
    match (panel, id, action) {
        (WHAT, "groups", UiAction::PickRow(row)) => {
            let Some((group, ..)) = GROUPS.iter().find(|x| x.1 == row) else {
                return Outcome::None;
            };
            match view.pick(*group, fields) {
                Pick::Shown => Outcome::Changed,
                Pick::GetOne => Outcome::GetCurrent,
            }
        }
        (WHAT, "wind-look", UiAction::SetChoice(i)) => {
            view.wind_barbs = *i == 0;
            Outcome::Changed
        }
        (WHAT, "lines", UiAction::SetBool(on)) => {
            view.pressure_lines = *on;
            Outcome::Changed
        }
        (PANEL, "models", UiAction::PickRow(source))
            if saved.iter().any(|d| &d.source == source) =>
        {
            *delete_asking = false;
            view.downloaded(source, fields);
            Outcome::Changed
        }
        (PANEL, "update", _) if press => oldest_drawn(saved, &shown, now_ms)
            .map_or(Outcome::None, |d| Outcome::Update(d.id.clone())),
        (PANEL, panel::ids::GET_ANOTHER, _) if press => Outcome::Open(GET),
        (PANEL, "delete", _) if press => {
            *delete_asking = true;
            Outcome::Redraw
        }
        (PANEL, "delete-no", _) if press => {
            *delete_asking = false;
            Outcome::Redraw
        }
        (PANEL, "delete-yes", _) if press && *delete_asking => {
            *delete_asking = false;
            Outcome::Delete(
                saved
                    .iter()
                    .filter(|d| d.source == shown)
                    .map(|d| d.id.clone())
                    .collect(),
            )
        }
        _ => Outcome::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datasets::{Area, FieldEntry, SavedRequest};

    const H: i64 = 3_600_000;
    const NOW: i64 = 40 * H;

    fn entry(quantity: Quantity, run_ms: i64) -> FieldEntry {
        FieldEntry {
            quantity,
            height_m: None,
            part: 0,
            columns: 2,
            rows: 2,
            steps: 2,
            first_ms: run_ms,
            last_ms: run_ms + 72 * H,
            south: 40.0,
            north: 50.0,
            west: -10.0,
            east: 0.0,
            offset: 0,
            len: 0,
        }
    }

    fn dataset(
        id: &str,
        model: Option<&str>,
        run_ms: i64,
        quantities: &[Quantity],
    ) -> DatasetIndex {
        let title = model
            .and_then(|m| download::catalogue().get(m))
            .map_or_else(|| id.to_string(), |m| m.title.clone());
        DatasetIndex {
            version: 1,
            id: id.to_string(),
            name: title.clone(),
            source: title,
            model: model.map(str::to_string),
            run_ms,
            area: None,
            size_bytes: 0,
            hash: String::new(),
            saved_ms: run_ms,
            skipped: Vec::new(),
            not_shown: Vec::new(),
            fields: quantities.iter().map(|q| entry(*q, run_ms)).collect(),
            request: model.map(|_| SavedRequest {
                area: Area {
                    south: 40.0,
                    west: -10.0,
                    north: 50.0,
                    east: 0.0,
                },
                days: 3,
                step_h: 3,
                params: "wind".to_string(),
            }),
        }
    }

    fn saved() -> Vec<DatasetIndex> {
        vec![
            dataset(
                "gfs-1",
                Some("gfs"),
                6 * H,
                &[Quantity::Wind, Quantity::Gust],
            ),
            dataset("ecmwf-1", Some("ecmwf0p25"), 12 * H, &[Quantity::Wind]),
        ]
    }

    /// Every field on the engine, as the datasets say.
    fn published(saved: &[DatasetIndex]) -> Vec<Field> {
        saved
            .iter()
            .flat_map(|d| {
                d.fields.iter().enumerate().map(move |(i, f)| Field {
                    id: format!("{}:{i}", d.id),
                    source: d.source.clone(),
                    run_ms: d.run_ms,
                    quantity: f.quantity,
                })
            })
            .collect()
    }

    fn gfs_view() -> View {
        View {
            source: Some(saved()[0].source.clone()),
            ..View::default()
        }
    }

    fn texts(cells: &[Cell]) -> Vec<String> {
        cells
            .iter()
            .filter_map(|c| match c {
                Cell::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    fn find<'a>(n: &'a Node, id: &str) -> Option<&'a Node> {
        if n.id == id {
            return Some(n);
        }
        n.children.iter().find_map(|c| find(c, id))
    }

    fn rows<'a>(n: &'a Node, id: &str) -> &'a UiRows {
        match &find(n, id).expect("the rows").kind {
            UiKind::Rows(r) => r,
            _ => panic!("{id} is not rows"),
        }
    }

    #[test]
    fn the_buttons_say_what_and_how_old() {
        let b = buttons(&gfs_view(), &saved(), NOW);
        let ids: Vec<&str> = b.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["what", "which", "get-here"]);
        assert_eq!(texts(&b[0].label), ["Wind"]);
        assert_eq!(b[0].opens.as_deref(), Some("what"));
        assert_eq!(texts(&b[1].label), ["GFS"]);
        assert!(matches!(&b[1].label[1], Cell::Age(a)
                if a.since_ms == 6 * H && a.old_after_ms == Some(24 * H as u64)));
        assert_eq!(b[1].opens.as_deref(), Some("main"));
        assert!(b[2].outside_only);
        assert_eq!(texts(&b[2].label), ["No forecast here. Get one"]);
        assert_eq!(b[2].opens.as_deref(), Some("here"));
    }

    #[test]
    fn with_nothing_saved_there_are_no_buttons() {
        assert!(buttons(&View::default(), &[], NOW).is_empty());
    }

    #[test]
    fn the_what_panel_lists_each_group_with_its_value_here() {
        let s = saved();
        let t = what_panel(&gfs_view(), &s, &published(&s));
        let r = rows(&t, "groups");
        assert_eq!(r.label, "");
        let titles: Vec<&str> = r.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Wind", "Gusts", "Waves", "Rain", "Pressure", "Current"]
        );
        assert_eq!(r.selected.as_deref(), Some("wind"));
        assert!(matches!(&r.rows[0].value, Some(Cell::FieldHere(f)) if f == &["gfs-1:0"]));
        assert!(matches!(&r.rows[1].value, Some(Cell::FieldHere(f)) if f == &["gfs-1:1"]));
        assert!(matches!(&r.rows[5].value, Some(Cell::Text(t)) if t == "Get one"));
        assert!(r.rows[2].value.is_none(), "no waves saved");
        let UiKind::Choice(c) = &find(&t, "wind-look").unwrap().kind else {
            panic!("a choice");
        };
        assert_eq!(c.label, "Show wind as");
        assert_eq!(c.options, ["Barbs", "Colours and barbs"]);
        assert!(matches!(&find(&t, "lines").unwrap().kind, UiKind::Toggle(t)
            if t.label == "Add pressure lines"));
    }

    #[test]
    fn what_to_show_leaves_out_what_does_not_apply() {
        let s = saved();
        let has = |group: Group| {
            let mut v = gfs_view();
            v.group = group;
            let t = what_panel(&v, &s, &published(&s));
            (find(&t, "wind-look").is_some(), find(&t, "lines").is_some())
        };
        assert_eq!(has(Group::Wind), (true, true));
        assert_eq!(has(Group::Gusts), (false, true));
        assert_eq!(has(Group::Pressure), (false, false));
        assert_eq!(has(Group::Current), (false, false));
    }
    fn main_panel(v: &View, s: &[DatasetIndex], now: i64, ask: bool, busy: bool) -> Node {
        weather_panel(v, s, &published(s), now, ask, busy, vec![])
    }

    fn label(t: &Node, id: &str) -> String {
        match &find(t, id).unwrap_or_else(|| panic!("no {id}")).kind {
            UiKind::Button(b) => b.label.clone(),
            UiKind::Text(x) => x.text.clone(),
            _ => panic!("{id}"),
        }
    }

    #[test]
    fn a_model_has_one_row_with_its_age_its_end_and_the_wind_here() {
        let mut s = saved();
        s.push(dataset(
            "gfs-2",
            Some("gfs"),
            18 * H,
            &[Quantity::Wind, Quantity::Gust],
        ));
        let t = main_panel(&gfs_view(), &s, NOW, false, false);
        let r = rows(&t, "models");
        assert_eq!(r.label, "");
        let titles: Vec<&str> = r.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["GFS", "ECMWF"], "newest first, one row each");
        let gfs = &r.rows[0];
        assert!(
            matches!(&gfs.detail[..], [Cell::Age(a), Cell::Text(w), Cell::Time(e)]
                if a.since_ms == 18 * H && w == "ends" && *e == 90 * H),
            "{:?} cells",
            gfs.detail.len()
        );
        assert!(matches!(&gfs.value, Some(Cell::FieldHere(f)) if f == &["gfs-2:0", "gfs-1:0"]));
        assert_eq!(r.selected.as_deref(), Some(gfs.id.as_str()));
        assert_eq!(label(&t, "update"), "Update GFS");
        assert_eq!(label(&t, "get-another"), "Get another");
        assert_eq!(label(&t, "delete"), "Delete GFS");
        let delete = find(&t, "delete").unwrap();
        assert!(delete.hints.is_empty());
        assert!(
            matches!(&delete.kind, UiKind::Button(b) if matches!(b.style, ButtonStyle::Danger))
        );
        let row: Vec<&str> = find(&t, "actions")
            .unwrap()
            .children
            .iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(row, ["update", "get-another"]);
        let order: Vec<&str> = t.children.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(order, ["models", "actions", "delete"]);
    }

    #[test]
    fn a_model_that_has_ended_stays_in_the_list_and_says_when() {
        let s = saved();
        // GFS ends at 78 h, ECMWF at 84 h.
        let t = main_panel(&gfs_view(), &s, 79 * H, false, false);
        let r = rows(&t, "models");
        let gfs = &r.rows[1];
        assert!(matches!(&gfs.detail[..], [Cell::Text(w), Cell::Time(e)]
                if w == "Forecast ended" && *e == 78 * H));
        assert!(matches!(gfs.level, Level::Warning));
        assert!(gfs.value.is_none());
        assert!(matches!(r.rows[0].level, Level::Info));
        assert_eq!(label(&t, "update"), "Update GFS");
        assert_eq!(ended_sources(&s, 78 * H), Vec::<String>::new());
        assert_eq!(ended_sources(&s, 79 * H), [s[0].source.clone()]);
    }

    #[test]
    fn a_file_with_no_run_time_says_its_age_is_not_known() {
        let s = vec![dataset("club.grb2", None, 0, &[Quantity::Wind])];
        let v = View {
            source: Some("club.grb2".into()),
            ..View::default()
        };
        let t = main_panel(&v, &s, H, false, false);
        assert_eq!(
            texts(&rows(&t, "models").rows[0].detail),
            ["age not known", "ends"]
        );
        assert_eq!(
            texts(&buttons(&v, &s, H)[1].label),
            ["club.grb2", "age not known"]
        );
    }
    #[test]
    fn delete_asks_first() {
        let s = saved();
        let mut v = gfs_view();
        let t = main_panel(&v, &s, NOW, true, false);
        assert!(find(&t, "delete").is_none());
        assert_eq!(label(&t, "delete-ask"), "Delete GFS?");
        assert_eq!(
            label(&t, "delete-why"),
            "You need internet to get it again."
        );
        assert_eq!(label(&t, "delete-yes"), "Delete");
        assert_eq!(label(&t, "delete-no"), "Keep");
        let (mut asking, fields) = (false, published(&s));
        let press = |n: &str, asking: &mut bool, v: &mut View| {
            handle("main", n, &UiAction::Press, v, &s, &fields, NOW, asking)
        };
        assert_eq!(press("delete", &mut asking, &mut v), Outcome::Redraw);
        assert!(asking);
        assert_eq!(press("delete-no", &mut asking, &mut v), Outcome::Redraw);
        assert!(!asking);
        press("delete", &mut asking, &mut v);
        assert_eq!(
            press("delete-yes", &mut asking, &mut v),
            Outcome::Delete(vec!["gfs-1".to_string()])
        );
    }
    #[test]
    fn an_opened_file_has_no_update() {
        let s = vec![dataset("club.grb2", None, H, &[Quantity::Wind])];
        let v = View {
            source: Some("club.grb2".into()),
            ..View::default()
        };
        let t = main_panel(&v, &s, NOW, false, false);
        assert!(find(&t, "update").is_none());
        assert!(find(&t, "get-another").is_some());
        assert_eq!(rows(&t, "models").rows[0].title, "club.grb2");
        let ask = main_panel(&v, &s, NOW, true, false);
        assert!(
            find(&ask, "delete-why").is_none(),
            "a file is not from the net"
        );
        // Also when the file says which model it is from: an opened file
        // has the hash of its content.
        let mut named = vec![dataset("gfs-file", Some("gfs"), H, &[Quantity::Wind])];
        named[0].hash = "0123456789abcdef".to_string();
        let v = View {
            source: Some(named[0].source.clone()),
            ..View::default()
        };
        let ask = main_panel(&v, &named, NOW, true, false);
        assert!(find(&ask, "delete-why").is_none());
    }

    #[test]
    fn picks_change_the_view_and_update_is_the_newest_download() {
        let s = saved();
        let fields = published(&s);
        let mut v = gfs_view();
        let mut ask = false;
        let pick = |id: &str| UiAction::PickRow(id.to_string());
        let mut act = |panel: &str, node: &str, a: UiAction, v: &mut View| {
            handle(panel, node, &a, v, &s, &fields, NOW, &mut ask)
        };
        assert_eq!(
            act("what", "groups", pick("gusts"), &mut v),
            Outcome::Changed
        );
        assert_eq!(v.group, Group::Gusts);
        assert_eq!(
            act("what", "groups", pick("current"), &mut v),
            Outcome::GetCurrent
        );
        assert_eq!(v.group, Group::Gusts);
        act("what", "lines", UiAction::SetBool(true), &mut v);
        act("what", "wind-look", UiAction::SetChoice(1), &mut v);
        assert!(v.pressure_lines && !v.wind_barbs);
        assert_eq!(
            act("main", "models", pick(&s[1].source), &mut v),
            Outcome::Changed
        );
        assert_eq!(v.source.as_deref(), Some(s[1].source.as_str()));
        assert_eq!(v.group, Group::Wind, "ECMWF has no gusts");
        assert_eq!(
            act("main", "update", UiAction::Press, &mut v),
            Outcome::Update("ecmwf-1".to_string())
        );
        assert_eq!(
            act("main", "get-another", UiAction::Press, &mut v),
            Outcome::Open("get")
        );
    }

    /// Two GFS forecasts: an older one east of the newer one's area.
    fn two_areas() -> Vec<DatasetIndex> {
        let old = dataset("gfs-here", Some("gfs"), 6 * H, &[Quantity::Wind]);
        let mut new = dataset("gfs-there", Some("gfs"), 30 * H, &[Quantity::Wind]);
        for f in &mut new.fields {
            (f.west, f.east) = (20.0, 30.0);
        }
        vec![old, new]
    }

    #[test]
    fn the_age_is_that_of_the_oldest_area_still_drawn() {
        let s = two_areas();
        let b = buttons(&gfs_view(), &s, NOW);
        assert!(matches!(&b[1].label[1], Cell::Age(a) if a.since_ms == 6 * H));
        let n = main_panel(&gfs_view(), &s, NOW, false, false);
        let age = &rows(&n, "models").rows[0].detail[0];
        assert!(matches!(age, Cell::Age(a) if a.since_ms == 6 * H));
        // Update fetches that one.
        let out = handle(
            "main",
            "update",
            &UiAction::Press,
            &mut gfs_view(),
            &s,
            &published(&s),
            NOW,
            &mut false,
        );
        assert_eq!(out, Outcome::Update("gfs-here".into()));
    }

    #[test]
    fn an_old_one_that_is_covered_or_over_does_not_age_the_button() {
        let since = |s: &[DatasetIndex], now| match &buttons(&gfs_view(), s, now)[1].label[1] {
            Cell::Age(a) => a.since_ms,
            other => panic!("{other:?}"),
        };
        let mut s = two_areas();
        // Its last step is past: it draws nothing.
        assert_eq!(since(&s, 6 * H + 73 * H), 30 * H);
        // The new one has all of its area.
        for f in &mut s[1].fields {
            (f.west, f.east) = (-10.0, 0.0);
        }
        assert_eq!(since(&s, NOW), 30 * H);
    }

    #[test]
    fn update_and_delete_are_off_while_a_job_runs() {
        let s = saved();
        let n = main_panel(&gfs_view(), &s, NOW, false, true);
        for id in ["update", "delete"] {
            assert!(find(&n, id).unwrap().off.is_some(), "{id}");
        }
        // Also the yes to a question that was asked before the job started.
        let n = main_panel(&gfs_view(), &s, NOW, true, true);
        assert!(find(&n, "delete-yes").unwrap().off.is_some());
        assert!(find(&n, "delete-no").unwrap().off.is_none());
    }

    /// The app refuses a whole panel for a cell with more than 8 ids, so
    /// many areas of one model must not reach it.
    #[test]
    fn many_areas_of_one_model_stay_within_the_apps_limit() {
        let s: Vec<DatasetIndex> = (0..10)
            .map(|i| {
                let id = format!("gfs-{i}");
                let mut d = dataset(&id, Some("gfs"), (i + 1) * H, &[Quantity::Wind]);
                for f in &mut d.fields {
                    (f.west, f.east) = (10.0 * i as f64, 10.0 * i as f64 + 5.0);
                }
                d
            })
            .collect();
        let count = |n: &Node, list: &str| -> usize {
            let row = &rows(n, list).rows[0];
            match &row.value {
                Some(Cell::FieldHere(ids)) => ids.len(),
                other => panic!("{other:?}"),
            }
        };
        let v = gfs_view();
        assert_eq!(count(&main_panel(&v, &s, NOW, false, false), "models"), 8);
        assert_eq!(count(&what_panel(&v, &s, &published(&s)), "groups"), 8);
    }

    /// A failed download says how old the forecast on show is: the model on
    /// the chart, by its oldest run still drawn.
    #[test]
    fn the_run_on_show_is_the_oldest_one_still_drawn() {
        let mut s = two_areas();
        s.push(dataset("ecmwf-1", Some("ecmwf0p25"), H, &[Quantity::Wind]));
        assert_eq!(shown_run_ms(&gfs_view(), &s, NOW), Some(6 * H));
        assert_eq!(shown_run_ms(&View::default(), &s, NOW), None);
    }

    #[test]
    fn two_areas_of_one_model_say_so() {
        let s = two_areas();
        let n = main_panel(&gfs_view(), &s, NOW, true, false);
        let row = &rows(&n, "models").rows[0];
        assert!(texts(&row.detail).contains(&"2 areas".to_string()));
        assert_eq!(label(&n, "delete-ask"), "Delete GFS, 2 areas?");
    }
}
