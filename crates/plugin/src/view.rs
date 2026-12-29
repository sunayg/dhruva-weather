// SPDX-License-Identifier: GPL-3.0-or-later
//! What the chart shows of the saved forecasts: one model at a time, one
//! quantity, and pressure lines on top if asked. Plain logic: the caller
//! gives the fields on the engine and gets back the list to draw, and keeps
//! the [`View`] between starts.

use crate::grids::Quantity;
use serde::{Deserialize, Serialize};

/// The most fields the engine takes in one list.
const MAX_SHOWN: usize = 16;

/// One field on the engine, as the plugin published it.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: String,
    /// The model or file name: what "one model" means.
    pub source: String,
    pub run_ms: i64,
    pub quantity: Quantity,
}

/// How the engine draws a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Barbs,
    Arrows,
    Isolines,
    Shading,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldShow {
    pub field: String,
    pub look: Look,
}

/// What the person picks on the What button.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Group {
    #[default]
    Wind,
    Gusts,
    Waves,
    Rain,
    Pressure,
    Current,
}

impl Group {
    /// The quantity that must be there for the group to be offered.
    pub(crate) fn main(self) -> Quantity {
        match self {
            Group::Wind => Quantity::Wind,
            Group::Gusts => Quantity::Gust,
            Group::Waves => Quantity::WaveHeight,
            Group::Rain => Quantity::Rain,
            Group::Pressure => Quantity::PressureMsl,
            Group::Current => Quantity::Current,
        }
    }
}

/// How [`View::pick`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Shown,
    /// No saved model has it: offer to get one.
    GetOne,
}

/// What shows, kept as `view.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub source: Option<String>,
    pub group: Group,
    pub pressure_lines: bool,
    /// Barbs without the colours. A new name on purpose: the old
    /// `wind_colours: false` was also the default, so it is not a choice.
    pub wind_barbs: bool,
    /// The model that showed before a current model took over.
    pub before_current: Option<String>,
}

fn has(fields: &[Field], source: &str, group: Group) -> bool {
    fields
        .iter()
        .any(|f| f.source == source && f.quantity == group.main())
}

/// The newest model that has `group`. Ties go by name, so the order the
/// fields come in never matters.
fn newest_with(fields: &[Field], group: Group) -> Option<&str> {
    fields
        .iter()
        .filter(|f| f.quantity == group.main())
        .max_by(|a, b| (a.run_ms, &a.source).cmp(&(b.run_ms, &b.source)))
        .map(|f| f.source.as_str())
}

impl View {
    /// Shows `source`, remembering the model a current model takes over from.
    fn switch(&mut self, source: &str, fields: &[Field]) {
        let currents_only =
            |s: &str| !has(fields, s, Group::Wind) && has(fields, s, Group::Current);
        if let Some(old) = &self.source
            && currents_only(source)
            && !currents_only(old)
        {
            self.before_current = Some(old.clone());
        }
        self.source = Some(source.to_string());
    }

    /// Shows `source`: the quantity stays if it has it, else wind, or
    /// current for a current model.
    pub fn downloaded(&mut self, source: &str, fields: &[Field]) {
        self.switch(source, fields);
        if !has(fields, source, self.group) {
            self.group = [Group::Wind, Group::Current, Group::Pressure, Group::Waves]
                .into_iter()
                .find(|g| has(fields, source, *g))
                .unwrap_or_default();
        }
    }

    /// Keeps the choice while its model is saved, else shows the newest
    /// wind left (or current). `fields` is everything saved, not only what
    /// has reached the engine yet.
    pub fn settle(&mut self, fields: &[Field]) {
        if let Some(s) = self.source.clone()
            && fields.iter().any(|f| f.source == s)
        {
            // The one that had the quantity on show may be gone.
            if !has(fields, &s, self.group) {
                self.downloaded(&s, fields);
            }
            return;
        }
        let next = newest_with(fields, Group::Wind)
            .or_else(|| newest_with(fields, Group::Current))
            .or_else(|| fields.first().map(|f| f.source.as_str()))
            .map(str::to_string);
        match next {
            Some(source) => self.downloaded(&source, fields),
            None => self.source = None,
        }
    }

    /// The person picks a quantity: the model on show, if it has it, else
    /// the newest that does (currents come from their own models).
    pub fn pick(&mut self, group: Group, fields: &[Field]) -> Pick {
        let source = match &self.source {
            Some(s) if has(fields, s, group) => s.clone(),
            _ => match self
                .before_current
                .as_deref()
                .filter(|s| has(fields, s, group))
                .or_else(|| newest_with(fields, group))
            {
                Some(s) => s.to_string(),
                None => return Pick::GetOne,
            },
        };
        self.switch(&source, fields);
        self.group = group;
        Pick::Shown
    }
}

/// Whether to tell the app what to draw. A call inside a job switches the
/// plugin back on, so a job that brought nothing new and only took fields
/// away says nothing: the app drops those itself. What a person picked
/// (`picked`) is told whenever it differs, also when it only takes away.
pub fn needs_show(
    in_job: bool,
    new_data: bool,
    picked: bool,
    list: &[FieldShow],
    last: Option<&[FieldShow]>,
) -> bool {
    !in_job
        || new_data
        || last.is_none_or(|l| (picked && l != list) || list.iter().any(|f| !l.contains(f)))
}

/// The fields to draw: all areas and runs of the model on show, newest
/// first. Pressure lines come last, so they lie on top.
pub fn show_list(view: &View, fields: &[Field]) -> Vec<FieldShow> {
    let Some(source) = &view.source else {
        return Vec::new();
    };
    let wind = if view.wind_barbs {
        Look::Barbs
    } else {
        Look::Shading
    };
    let mut wanted: Vec<(Quantity, Look)> = match view.group {
        Group::Wind => vec![(Quantity::Wind, wind)],
        Group::Gusts => vec![(Quantity::Gust, Look::Shading)],
        Group::Waves => vec![
            (Quantity::WaveHeight, Look::Shading),
            (Quantity::WaveDir, Look::Arrows),
        ],
        Group::Rain => vec![(Quantity::Rain, Look::Shading)],
        Group::Pressure => vec![(Quantity::PressureMsl, Look::Isolines)],
        Group::Current => vec![(Quantity::Current, Look::Arrows)],
    };
    if view.pressure_lines && view.group != Group::Pressure {
        wanted.push((Quantity::PressureMsl, Look::Isolines));
    }
    let mut mine: Vec<&Field> = fields.iter().filter(|f| &f.source == source).collect();
    mine.sort_by(|a, b| (b.run_ms, &b.id).cmp(&(a.run_ms, &a.id)));
    let mut out: Vec<FieldShow> = wanted
        .iter()
        .flat_map(|(q, look)| {
            mine.iter()
                .filter(move |f| f.quantity == *q)
                .map(move |f| FieldShow {
                    field: f.id.clone(),
                    look: *look,
                })
        })
        .collect();
    out.truncate(MAX_SHOWN);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;

    fn model(source: &str, run_ms: i64, quantities: &[Quantity]) -> Vec<Field> {
        quantities
            .iter()
            .map(|q| Field {
                id: format!("{source}-{}-{}", run_ms / H, q.label()),
                source: source.to_string(),
                run_ms,
                quantity: *q,
            })
            .collect()
    }

    const ALL: &[Quantity] = &[
        Quantity::Wind,
        Quantity::Gust,
        Quantity::PressureMsl,
        Quantity::WaveHeight,
        Quantity::WaveDir,
        Quantity::WavePeriod,
        Quantity::Rain,
    ];

    fn saved() -> Vec<Field> {
        [
            model("GFS", 6 * H, ALL),
            model("ECMWF", 12 * H, &[Quantity::Wind, Quantity::PressureMsl]),
            model("SMOC", 3 * H, &[Quantity::Current]),
        ]
        .concat()
    }

    fn shown(v: &View, fields: &[Field]) -> Vec<(String, Look)> {
        show_list(v, fields)
            .into_iter()
            .map(|s| (s.field, s.look))
            .collect()
    }

    fn view(source: &str, group: Group) -> View {
        View {
            source: Some(source.to_string()),
            group,
            ..View::default()
        }
    }

    #[test]
    fn wind_starts_with_colours_also_over_a_view_saved_before() {
        // Earlier builds saved `wind_colours: false` whether or not anyone
        // had picked barbs.
        let old = r#"{"source":"GFS","group":"Wind","wind_colours":false}"#;
        let mut v: View = serde_json::from_str(old).unwrap();
        assert_eq!(shown(&v, &saved()), [("GFS-6-Wind".into(), Look::Shading)]);
        // A choice made from now on is kept.
        v.wind_barbs = true;
        let v: View = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(shown(&v, &saved()), [("GFS-6-Wind".into(), Look::Barbs)]);
    }

    #[test]
    fn one_model_shows_at_a_time() {
        let v = view("GFS", Group::Wind);
        assert_eq!(shown(&v, &saved()), [("GFS-6-Wind".into(), Look::Shading)]);
        let mut v = v;
        v.wind_barbs = true;
        assert_eq!(shown(&v, &saved()), [("GFS-6-Wind".into(), Look::Barbs)]);
    }

    #[test]
    fn two_areas_of_one_model_show_together_newest_first_at_most_16() {
        let fields: Vec<Field> = (0..20)
            .flat_map(|i| model("GFS", i * H, &[Quantity::Wind]))
            .collect();
        let s = shown(&view("GFS", Group::Wind), &fields);
        assert_eq!(s.len(), 16);
        assert_eq!(s[0].0, "GFS-19-Wind");
    }

    #[test]
    fn waves_is_height_and_direction() {
        assert_eq!(
            shown(&view("GFS", Group::Waves), &saved()),
            [
                ("GFS-6-Wave height".into(), Look::Shading),
                ("GFS-6-Wave direction".into(), Look::Arrows)
            ]
        );
    }

    #[test]
    fn pressure_lines_go_over_any_group() {
        for group in [Group::Wind, Group::Rain, Group::Pressure] {
            let mut v = view("GFS", group);
            v.pressure_lines = true;
            let s = shown(&v, &saved());
            let lines = s.iter().filter(|(f, _)| f == "GFS-6-Pressure").count();
            assert_eq!(lines, 1, "{group:?}: {s:?}");
            assert_eq!(s.last().unwrap().1, Look::Isolines);
        }
    }

    #[test]
    fn a_new_download_shows_itself() {
        let mut v = view("GFS", Group::Gusts);
        let fields = [saved(), model("ICON", 9 * H, ALL)].concat();
        v.downloaded("ICON", &fields);
        assert_eq!((v.source.as_deref(), v.group), (Some("ICON"), Group::Gusts));
        // Without gusts: wind. A current model: current.
        v.downloaded("ECMWF", &fields);
        assert_eq!((v.source.as_deref(), v.group), (Some("ECMWF"), Group::Wind));
        v.downloaded("SMOC", &fields);
        assert_eq!(
            (v.source.as_deref(), v.group),
            (Some("SMOC"), Group::Current)
        );
    }

    #[test]
    fn start_up_changes_nothing_whatever_order_the_fields_come_in() {
        let chosen = view("GFS", Group::Gusts);
        let mut fields = saved();
        for _ in 0..fields.len() {
            fields.rotate_left(1);
            let mut v = chosen.clone();
            v.settle(&fields);
            assert_eq!(v, chosen);
        }
        // Nothing chosen yet: the newest wind, the same in any order.
        for _ in 0..fields.len() {
            fields.rotate_left(1);
            let mut v = View::default();
            v.settle(&fields);
            assert_eq!(v.source.as_deref(), Some("ECMWF"));
        }
    }

    #[test]
    fn deleting_the_shown_model_shows_the_newest_left() {
        let mut v = view("ECMWF", Group::Wind);
        let left: Vec<Field> = saved()
            .into_iter()
            .filter(|f| f.source != "ECMWF")
            .collect();
        v.settle(&left);
        assert_eq!(v.source.as_deref(), Some("GFS"));
        // Only currents left: current.
        let left: Vec<Field> = left.into_iter().filter(|f| f.source == "SMOC").collect();
        v.settle(&left);
        assert_eq!(
            (v.source.as_deref(), v.group),
            (Some("SMOC"), Group::Current)
        );
        v.settle(&[]);
        assert_eq!(v.source, None);
        assert!(show_list(&v, &[]).is_empty());
    }

    #[test]
    fn choosing_current_goes_to_a_current_model_and_back() {
        let mut v = view("GFS", Group::Gusts);
        assert_eq!(v.pick(Group::Current, &saved()), Pick::Shown);
        assert_eq!(v.source.as_deref(), Some("SMOC"));
        assert_eq!(v.pick(Group::Wind, &saved()), Pick::Shown);
        assert_eq!((v.source.as_deref(), v.group), (Some("GFS"), Group::Wind));
    }

    #[test]
    fn wind_after_current_goes_back_to_the_model_before() {
        // GFS, not the newer ECMWF, however the currents came to show.
        let fields = saved();
        let mut v = view("GFS", Group::Wind);
        v.pick(Group::Current, &fields);
        assert_eq!(v.pick(Group::Wind, &fields), Pick::Shown);
        assert_eq!(v.source.as_deref(), Some("GFS"));
        v.downloaded("SMOC", &fields);
        v.pick(Group::Gusts, &fields);
        assert_eq!(v.source.as_deref(), Some("GFS"));
        // Deleted since: the newest that has it.
        v.pick(Group::Current, &fields);
        let left: Vec<Field> = fields.into_iter().filter(|f| f.source != "GFS").collect();
        v.pick(Group::Wind, &left);
        assert_eq!(v.source.as_deref(), Some("ECMWF"));
    }

    #[test]
    fn choosing_current_without_a_current_model_offers_to_get_one() {
        let fields = model("GFS", 6 * H, ALL);
        let mut v = view("GFS", Group::Wind);
        assert_eq!(v.pick(Group::Current, &fields), Pick::GetOne);
        assert_eq!(v, view("GFS", Group::Wind), "nothing changes");
    }

    #[test]
    fn the_view_is_kept_between_starts() {
        let mut v = view("GFS", Group::Waves);
        v.pressure_lines = true;
        let text = serde_json::to_string(&v).unwrap();
        assert_eq!(serde_json::from_str::<View>(&text).unwrap(), v);
        // An older or damaged file is the default, field by field.
        assert_eq!(serde_json::from_str::<View>("{}").unwrap(), View::default());
    }

    #[test]
    fn a_quantity_the_model_lost_goes_back_to_wind() {
        let mut v = view("GFS", Group::Waves);
        v.settle(&model("GFS", 6 * H, &[Quantity::Wind]));
        assert_eq!(v.group, Group::Wind);
    }

    #[test]
    fn a_job_that_only_took_fields_away_does_not_ask_again() {
        let list = |ids: &[&str]| -> Vec<FieldShow> {
            ids.iter()
                .map(|id| FieldShow {
                    field: (*id).to_string(),
                    look: Look::Barbs,
                })
                .collect()
        };
        let last = list(&["a", "b"]);
        // In a job, asking turns a switched-off plugin back on.
        assert!(!needs_show(true, false, false, &list(&["a"]), Some(&last)));
        assert!(!needs_show(true, false, false, &last, Some(&last)));
        assert!(needs_show(true, false, false, &list(&["c"]), Some(&last)));
        // A person's pick is told, even when it only takes a layer away.
        assert!(needs_show(true, false, true, &list(&["a"]), Some(&last)));
        assert!(!needs_show(true, false, true, &last, Some(&last)));
        // A download or an opened file is asked to be seen.
        assert!(needs_show(true, true, false, &last, Some(&last)));
        // Outside a job it turns nothing on.
        assert!(needs_show(false, false, false, &last, Some(&last)));
    }
}
