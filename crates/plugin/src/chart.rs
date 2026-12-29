// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin's buttons on the chart and its two pick panels, "what to show"
//! and "which forecast". Pure functions of the saved forecasts and the
//! [`View`]; `plugin.rs` gathers both and hands the results to the app.

use crate::datasets::{self, DatasetIndex};
use crate::download;
use crate::grids::Quantity;
use crate::panel;
use crate::view::{Field, Group, Pick, View};
use dhruva_plugin_sdk::prelude::*;

/// The two pick panels.
pub const WHAT: &str = "what";
pub const WHICH: &str = "which";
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

/// The model on show with no step left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub name: String,
    /// Its last step, UTC ms.
    pub at_ms: i64,
    /// The forecast Update fetches again, if it can be.
    pub update: Option<String>,
}

/// Whether the model on show has no data left now.
pub fn ended(view: &View, saved: &[DatasetIndex], now_ms: i64) -> Option<Ended> {
    let source = view.source.as_deref()?;
    let at_ms = saved
        .iter()
        .filter(|d| d.source == source)
        .flat_map(|d| d.fields.iter().map(|f| f.last_ms))
        .max()?;
    let d = newest(saved, source).filter(|_| at_ms < now_ms)?;
    Some(Ended {
        name: name_of(d),
        at_ms,
        update: (d.model.is_some() && d.request.is_some()).then(|| d.id.clone()),
    })
}

/// The ids of a source's fields of one quantity, newest run first.
fn ids_of(fields: &[Field], source: &str, quantity: Quantity) -> Vec<String> {
    let mut v: Vec<&Field> = fields
        .iter()
        .filter(|f| f.source == source && f.quantity == quantity)
        .collect();
    v.sort_by(|a, b| (b.run_ms, &a.id).cmp(&(a.run_ms, &b.id)));
    v.into_iter().map(|f| f.id.clone()).collect()
}

fn here(ids: Vec<String>) -> Option<Cell> {
    (!ids.is_empty()).then_some(Cell::FieldHere(ids))
}

fn text(t: impl Into<String>) -> Cell {
    Cell::Text(t.into())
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
    let mut get = button("get-here", vec![text("No forecast here. Get it")], HERE);
    get.outside_only = true;
    vec![
        button("what", vec![text(group_name(view.group))], WHAT),
        button(
            "which",
            vec![text(format!("{},", name_of(shown))), age(shown.run_ms)],
            WHICH,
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
                value: here(ids),
                level: Level::Info,
            }
        })
        .collect();
    let selected = GROUPS
        .iter()
        .find(|x| x.0 == view.group)
        .map(|x| x.1.to_string());
    node(
        "root",
        UiKind::Column,
        vec![
            node(
                "groups",
                UiKind::Rows(UiRows {
                    label: "Show".to_string(),
                    rows,
                    selected,
                }),
                vec![],
            ),
            node(
                "wind-look",
                UiKind::Choice(UiChoice {
                    label: "Wind as".to_string(),
                    options: vec!["Barbs".to_string(), "Colours".to_string()],
                    selected: u32::from(!view.wind_barbs),
                }),
                vec![],
            ),
            node(
                "lines",
                UiKind::Toggle(UiToggle {
                    label: "Pressure lines on top".to_string(),
                    on: view.pressure_lines,
                }),
                vec![],
            ),
        ],
    )
}

/// "Which forecast": one row per model, then Update, Get another and Delete.
/// `messages` is what the last job said.
pub fn which_panel(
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
            let until = saved
                .iter()
                .filter(|x| x.source == d.source)
                .flat_map(|x| x.fields.iter().map(|f| f.last_ms))
                .max()
                .unwrap_or(d.run_ms);
            let mut wind = ids_of(fields, &d.source, Quantity::Wind);
            if wind.is_empty() {
                wind = ids_of(fields, &d.source, Quantity::Current);
            }
            let mut detail = vec![
                text("Made"),
                Cell::Time(d.run_ms),
                age(d.run_ms),
                text("Until"),
                Cell::Time(until),
            ];
            let areas = areas_of(saved, &d.source);
            if areas > 1 {
                detail.push(text(format!("{areas} areas")));
            }
            UiRow {
                id: d.source.clone(),
                title: name_of(d),
                detail,
                value: here(wind),
                level: Level::Info,
            }
        })
        .collect();
    let mut kids = messages;
    kids.push(node(
        "models",
        UiKind::Rows(UiRows {
            label: "Which forecast".to_string(),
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
    if let Some(d) = shown.filter(|d| d.model.is_some() && d.request.is_some()) {
        kids.push(when_free(button_node(
            "update",
            format!("Update {}", name_of(d)),
            ButtonStyle::Primary,
        )));
    }
    kids.push(button_node(
        "get-another",
        "Get another",
        ButtonStyle::Normal,
    ));
    if let Some(d) = shown {
        if delete_ask {
            kids.push(node(
                "delete-ask",
                UiKind::Text(UiText {
                    text: match areas_of(saved, &d.source) {
                        1 => format!("Delete {}?", name_of(d)),
                        n => format!("Delete {}, {n} areas?", name_of(d)),
                    },
                    style: TextStyle::Body,
                }),
                vec![],
            ));
            kids.push(node(
                "delete-row",
                UiKind::Row,
                vec![
                    button_node("delete-yes", panel::text::DELETE, ButtonStyle::Danger),
                    button_node("delete-no", panel::text::KEEP, ButtonStyle::Normal),
                ],
            ));
        } else {
            kids.push(when_free(button_node(
                "delete",
                format!("Delete {}", name_of(d)),
                ButtonStyle::Normal,
            )));
        }
    }
    node("root", UiKind::Column, kids)
}

/// A press or a pick in the What or Which panel.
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
        (WHICH, "models", UiAction::PickRow(source))
            if saved.iter().any(|d| &d.source == source) =>
        {
            *delete_asking = false;
            view.downloaded(source, fields);
            Outcome::Changed
        }
        (WHICH, "update", _) if press => oldest_drawn(saved, &shown, now_ms)
            .map_or(Outcome::None, |d| Outcome::Update(d.id.clone())),
        (WHICH, "get-another", _) if press => Outcome::Open(GET),
        (WHICH, "delete", _) if press => {
            *delete_asking = true;
            Outcome::Redraw
        }
        (WHICH, "delete-no", _) if press => {
            *delete_asking = false;
            Outcome::Redraw
        }
        (WHICH, "delete-yes", _) if press && *delete_asking => {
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
        assert_eq!(texts(&b[1].label), ["GFS,"]);
        assert!(matches!(&b[1].label[1], Cell::Age(a)
                if a.since_ms == 6 * H && a.old_after_ms == Some(24 * H as u64)));
        assert_eq!(b[1].opens.as_deref(), Some("which"));
        assert!(b[2].outside_only);
        assert_eq!(texts(&b[2].label), ["No forecast here. Get it"]);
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
        let titles: Vec<&str> = r.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Wind", "Gusts", "Waves", "Rain", "Pressure", "Current"]
        );
        assert_eq!(r.selected.as_deref(), Some("wind"));
        assert!(matches!(&r.rows[0].value, Some(Cell::FieldHere(f)) if f == &["gfs-1:0"]));
        assert!(matches!(&r.rows[1].value, Some(Cell::FieldHere(f)) if f == &["gfs-1:1"]));
        assert!(r.rows[5].value.is_none(), "no current saved");
        let UiKind::Choice(c) = &find(&t, "wind-look").unwrap().kind else {
            panic!("a choice");
        };
        assert_eq!(c.options, ["Barbs", "Colours"]);
        assert!(matches!(&find(&t, "lines").unwrap().kind, UiKind::Toggle(t)
            if t.label == "Pressure lines on top"));
    }

    #[test]
    fn a_model_has_one_row_with_made_until_and_the_wind_here() {
        let mut s = saved();
        s.push(dataset("gfs-2", Some("gfs"), 0, &[Quantity::Wind]));
        let t = which_panel(&gfs_view(), &s, &published(&s), NOW, false, false, vec![]);
        let r = rows(&t, "models");
        let titles: Vec<&str> = r.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["ECMWF", "GFS"], "newest first, one row each");
        let gfs = &r.rows[1];
        assert_eq!(texts(&gfs.detail), ["Made", "Until"]);
        assert!(matches!(&gfs.detail[1], Cell::Time(t) if *t == 6 * H));
        assert!(matches!(&gfs.detail[4], Cell::Time(t) if *t == 78 * H));
        assert!(matches!(&gfs.value, Some(Cell::FieldHere(f)) if f == &["gfs-1:0", "gfs-2:0"]));
        assert_eq!(r.selected.as_deref(), Some(gfs.id.as_str()));
        let label = |id: &str| match &find(&t, id).unwrap().kind {
            UiKind::Button(b) => b.label.clone(),
            _ => panic!("{id}"),
        };
        assert_eq!(label("update"), "Update GFS");
        assert_eq!(label("delete"), "Delete GFS");
        assert_eq!(label("get-another"), "Get another");
    }

    #[test]
    fn delete_asks_first() {
        let s = saved();
        let mut v = gfs_view();
        let t = which_panel(&v, &s, &published(&s), NOW, true, false, vec![]);
        assert!(find(&t, "delete").is_none());
        assert!(
            matches!(&find(&t, "delete-ask").unwrap().kind, UiKind::Text(t)
            if t.text == "Delete GFS?")
        );
        let (mut asking, fields) = (false, published(&s));
        let press = |n: &str, asking: &mut bool, v: &mut View| {
            handle("which", n, &UiAction::Press, v, &s, &fields, NOW, asking)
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
        let t = which_panel(&v, &s, &published(&s), NOW, false, false, vec![]);
        assert!(find(&t, "update").is_none());
        assert_eq!(rows(&t, "models").rows[0].title, "club.grb2");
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
            act("which", "models", pick(&s[1].source), &mut v),
            Outcome::Changed
        );
        assert_eq!(v.source.as_deref(), Some(s[1].source.as_str()));
        assert_eq!(v.group, Group::Wind, "ECMWF has no gusts");
        assert_eq!(
            act("which", "update", UiAction::Press, &mut v),
            Outcome::Update("ecmwf-1".to_string())
        );
        assert_eq!(
            act("which", "get-another", UiAction::Press, &mut v),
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
        let n = which_panel(&gfs_view(), &s, &published(&s), NOW, false, false, vec![]);
        let made = &rows(&n, "models").rows[0].detail[1];
        assert!(matches!(made, Cell::Time(t) if *t == 6 * H));
        // Update fetches that one.
        let out = handle(
            WHICH,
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
        let n = which_panel(&gfs_view(), &s, &published(&s), NOW, false, true, vec![]);
        for id in ["update", "delete"] {
            assert!(find(&n, id).unwrap().off.is_some(), "{id}");
        }
    }

    #[test]
    fn a_forecast_with_nothing_left_has_ended() {
        let s = saved();
        // GFS runs from 6 h to 78 h.
        assert_eq!(ended(&gfs_view(), &s, 78 * H), None);
        let e = ended(&gfs_view(), &s, 79 * H).expect("ended");
        assert_eq!((e.name.as_str(), e.at_ms), ("GFS", 78 * H));
        assert_eq!(e.update.as_deref(), Some("gfs-1"));
    }

    #[test]
    fn two_areas_of_one_model_say_so() {
        let s = two_areas();
        let n = which_panel(&gfs_view(), &s, &published(&s), NOW, true, false, vec![]);
        let row = &rows(&n, "models").rows[0];
        assert!(texts(&row.detail).contains(&"2 areas".to_string()));
        assert!(matches!(&find(&n, "delete-ask").unwrap().kind,
            UiKind::Text(t) if t.text == "Delete GFS, 2 areas?"));
    }
}
