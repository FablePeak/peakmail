//! The dates of a search, picked rather than typed: the button in the search
//! field, and the menu it opens with a calendar in it.
//!
//! All it does is write an operator into the box, `after:7d` or
//! `on:2026-10-23`. What is typed there by hand is shown by the button as well.

use peakmail_core::{civil_from_unix, unix_from_civil};
use peakmail_store::Search;

use crate::ui::prelude::*;
use crate::ui::{AnyElement, ClickEvent, Context, FontWeight, Position, SharedString, div, px, svg};

use crate::{
    clock::{local_offset, now_seconds},
    folder_menu::MenuTarget,
    i18n::{is_vietnamese, tr},
    icons, popup,
    theme::{Theme, tokens},
    workspace::Workspace,
};

/// The spans there is a line for: what each writes, and what it is called.
const PRESETS: [(&str, &str); 6] = [
    ("", "Any date"),
    ("on:today", "Today"),
    ("on:yesterday", "Yesterday"),
    ("after:7d", "Past 7 days"),
    ("after:30d", "Past 30 days"),
    ("after:1y", "Past year"),
];

/// The side of a day in the calendar.
const DAY: f32 = 30.;

/// How wide the menu is with the calendar in it.
const MENU_WIDTH: f32 = 7. * DAY + 10.;

/// What the top bar has on both sides of the search field, about.
const BESIDE_FIELD: f32 = 380.;

/// What the dates in a search come to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picked {
    Preset(usize),
    /// One day: year, month and day.
    Day(i64, i64, i64),
    Other,
}

fn picked(query: &str, now: i64) -> Picked {
    let span = |query: &str| {
        let search = Search::parse(query, now);
        (search.after, search.before)
    };
    let asked = span(query);
    if let Some(preset) = PRESETS.iter().position(|(operator, _)| span(operator) == asked) {
        return Picked::Preset(preset);
    }
    match asked {
        (Some(after), Some(before)) => {
            let (year, month, day, ..) = civil_from_unix(after + local_offset(after));
            match span(&format!("on:{year}-{month}-{day}")) == (Some(after), Some(before)) {
                true => Picked::Day(year, month, day),
                false => Picked::Other,
            }
        }
        _ => Picked::Other,
    }
}

/// A search with its dates replaced.
fn with_date(query: &str, operator: &str, now: i64) -> String {
    let rest = peakmail_store::search::without_dates(query, now);
    [rest.as_str(), operator].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

fn month_after(year: i64, month: i64, by: i64) -> (i64, i64) {
    let months = year * 12 + month - 1 + by;
    (months.div_euclid(12), months.rem_euclid(12) + 1)
}

/// The days of a month, and how many of its first week belong to the one
/// before it. A week starts on Monday.
fn days_of(year: i64, month: i64) -> (i64, i64) {
    let first = unix_from_civil(year, month, 1).div_euclid(86_400);
    let (next_year, next) = month_after(year, month, 1);
    let days = unix_from_civil(next_year, next, 1).div_euclid(86_400) - first;
    // 1970-01-01 was a Thursday.
    ((first + 3).rem_euclid(7), days)
}

fn day_label(year: i64, month: i64, day: i64) -> String {
    match is_vietnamese() {
        true => format!("{day}/{month}/{year}"),
        false => format!("{year}-{month:02}-{day:02}"),
    }
}

impl Workspace {
    pub(crate) fn render_date_button(&self, theme: &Theme, cx: &mut Context<Self>) -> crate::ui::Div {
        let picked = picked(&self.search_text, now_seconds());
        let label: SharedString = match picked {
            Picked::Preset(preset) => tr(PRESETS[preset].1).into(),
            Picked::Day(year, month, day) => day_label(year, month, day).into(),
            Picked::Other => tr("Chosen dates").into(),
        };
        let color = if picked == Picked::Preset(0) { theme.text_muted } else { theme.accent };
        div()
            .id("date-filter")
            .flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(theme.small_text_size)
            .text_color(color)
            .hover(|s| s.text_color(theme.text))
            .tooltip(tr("Search by date"))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let now = now_seconds();
                let (year, month) = match self::picked(&this.search_text, now) {
                    Picked::Day(year, month, _) => (year, month),
                    _ => {
                        let (year, month, ..) = civil_from_unix(now + local_offset(now));
                        (year, month)
                    }
                };
                // Under the end of the field, however it was pressed: a screen
                // reader does not say where.
                let window = this.window_width.min(4_000.);
                let field = tokens::SEARCH_WIDTH.min(window - BESIDE_FIELD);
                let at = Position {
                    x: px((window + field) / 2. - MENU_WIDTH),
                    y: px(tokens::TOP_BAR_HEIGHT - 4.),
                };
                this.open_folder_menu(MenuTarget::Dates { year, month }, at, cx);
            }))
            .child(label)
            .child(svg().path(icons::CHEVRON_DOWN).size(px(12.)).flex_shrink_0().text_color(color))
    }

    fn pick_date(&mut self, operator: &str, cx: &mut Context<Self>) {
        self.close_folder_menu(cx);
        let text = with_date(&self.search_text, operator, now_seconds());
        self.search.update(cx, |input, cx| input.set_content(text, cx));
    }

    /// The lines of the menu and how high they are together.
    pub(crate) fn date_menu_items(
        &self,
        (year, month): (i64, i64),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, f32) {
        let now = now_seconds();
        let picked = picked(&self.search_text, now);
        let mut items: Vec<AnyElement> = PRESETS
            .iter()
            .enumerate()
            .map(|(index, &(operator, label))| {
                popup::menu_choice(("date-preset", index), false, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_date(operator, cx)))
                    .child(popup::tick(picked == Picked::Preset(index), theme))
                    .child(tr(label))
                    .into_any_element()
            })
            .collect();
        items.push(popup::menu_divider(theme).into_any_element());

        let step = |id: &'static str, sign: &'static str, tip: &'static str, by: i64, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(DAY))
                .flex_shrink_0()
                .rounded(px(tokens::MENU_ROW_RADIUS))
                .cursor_pointer()
                .hover(|s| s.bg(theme.hover))
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let (year, month) = month_after(year, month, by);
                    if let Some(menu) = &mut this.folder_menu {
                        menu.target = MenuTarget::Dates { year, month };
                    }
                    cx.notify();
                }))
                .text_size(px(tokens::HEADING))
                .child(sign)
        };
        let title = match is_vietnamese() {
            true => format!("Tháng {month}, {year}"),
            false => {
                const MONTHS: [&str; 12] = [
                    "January", "February", "March", "April", "May", "June", "July", "August", "September",
                    "October", "November", "December",
                ];
                format!("{} {year}", MONTHS[month as usize - 1])
            }
        };
        items.push(
            div()
                .flex()
                .items_center()
                .child(step("month-before", "\u{2039}", tr("Previous month"), -1, cx))
                .child(
                    div().flex_1().flex().justify_center().font_weight(FontWeight::SEMIBOLD).child(title),
                )
                .child(step("month-after", "\u{203a}", tr("Next month"), 1, cx))
                .into_any_element(),
        );

        let cell = || div().flex().items_center().justify_center().w(px(DAY)).flex_shrink_0();
        let names = match is_vietnamese() {
            true => ["T2", "T3", "T4", "T5", "T6", "T7", "CN"],
            false => ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"],
        };
        items.push(
            div()
                .flex()
                .text_size(theme.small_text_size)
                .text_color(theme.text_faint)
                .children(names.map(|name| cell().h(px(20.)).child(name)))
                .into_any_element(),
        );

        let (before, days) = days_of(year, month);
        let today = {
            let (year, month, day, ..) = civil_from_unix(now + local_offset(now));
            (year, month, day)
        };
        for week in 0..6 {
            // Six weeks whatever the month, so that the menu keeps its size
            // and the arrows stay under the pointer.
            items.push(
                div()
                    .flex()
                    .h(px(DAY))
                    .children((0..7).map(|weekday| {
                        let day = week * 7 + weekday - before + 1;
                        if !(1..=days).contains(&day) {
                            return cell();
                        }
                        let label = SharedString::from(day.to_string());
                        if (year, month, day) > today {
                            return cell().h(px(DAY)).text_color(theme.text_faint.opacity(0.6)).child(label);
                        }
                        let chosen = match picked {
                            Picked::Day(y, m, d) => (y, m, d) == (year, month, day),
                            Picked::Preset(1) => (year, month, day) == today,
                            _ => false,
                        };
                        cell()
                            .id(("day", day as usize))
                            .h(px(DAY))
                            .rounded(px(tokens::MENU_ROW_RADIUS))
                            .cursor_pointer()
                            .when((year, month, day) == today, |s| {
                                s.text_color(theme.accent).font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(chosen, |s| s.bg(theme.selected))
                            .when(!chosen, |s| s.hover(|s| s.bg(theme.hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.pick_date(&format!("on:{year}-{month:02}-{day:02}"), cx)
                            }))
                            .child(label)
                    }))
                    .into_any_element(),
            );
        }
        let height = PRESETS.len() as f32 * tokens::MENU_ROW + 9. + DAY + 20. + 6. * DAY + 10.;
        (items, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-10-25, at noon.
    fn now() -> i64 {
        unix_from_civil(2026, 10, 25) + 43_200
    }

    #[test]
    fn the_button_says_what_is_in_the_box_however_it_got_there() {
        let picked = |query: &str| super::picked(query, now());
        assert_eq!(picked("invoice"), Picked::Preset(0));
        assert_eq!(picked("invoice on:TODAY"), Picked::Preset(1));
        assert_eq!(picked("after:7d is:unread"), Picked::Preset(3));
        assert_eq!(picked("on:23/10"), Picked::Day(2026, 10, 23));
        assert_eq!(picked("after:2026-10-23 before:2026-10-24"), Picked::Day(2026, 10, 23));
        assert_eq!(picked("before:2020"), Picked::Other);
        assert_eq!(picked("on:2025"), Picked::Other);
    }

    #[test]
    fn a_picked_date_takes_the_place_of_any_other() {
        let with = |query: &str, operator: &str| with_date(query, operator, now());
        assert_eq!(with("", "after:7d"), "after:7d");
        assert_eq!(with("invoice after:7d is:unread", "on:2026-10-23"), "invoice is:unread on:2026-10-23");
        assert_eq!(with("subject:\"the  roof\" before:2020", ""), "subject:\"the  roof\"");
    }

    #[test]
    fn a_month_starts_under_its_weekday() {
        // The 1st of October 2026 is a Thursday.
        assert_eq!(days_of(2026, 10), (3, 31));
        assert_eq!(days_of(2024, 2).1, 29);
        assert_eq!(month_after(2026, 1, -1), (2025, 12));
        assert_eq!(month_after(2026, 12, 1), (2027, 1));
        // A month of 31 days that starts on a Sunday is the longest there is.
        assert!((1..=12).all(|month| days_of(2026, month).0 + days_of(2026, month).1 <= 42));
    }
}
