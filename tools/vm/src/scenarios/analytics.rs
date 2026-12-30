//! Analytics: what its charts say under the pointer, and how the app says a
//! large count and a long time.

use std::time::Duration;

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};
use vapor_shared::duration_text;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, READ_TIMEOUT, SIDEBAR_OVERVIEW,
    STATUS_TIMEOUT, Scenario, SettingsPage, Start,
};
use crate::scenarios::decisions::{resize_and_save, window_size};
use crate::ui;

const SIDEBAR_ANALYTICS: &str = "id=sidebar.analytics";
const PAGE: &str = "id=page";
const BACK: &str = "id=settings.back";
const DAY: &str = "analytics.day";
const CARD: &str = "id=analytics.card";
/// The line under the large words of the page, or of the open answer.
const DETAIL: &str = "id=analytics.detail";
const STATISTICS: &str = "~/.vapor/state/statistics.sqlite";
/// The head of a page, and the edge of a card with what is in it.
const PAGE_HEAD: i64 = 60;
const CARD_EDGE: i64 = 36;

/// The button of a range, and the tile of a question.
fn range(name: &str) -> String {
    format!("id=analytics.range.{name}")
}

fn tile(question: &str) -> String {
    format!("id=analytics.tile.{question}")
}

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V187",
            name: "a-chart-says-its-value-whole",
            proves: "in the smallest window, the card with the value under the pointer is whole inside the window and over everything, at the first and the last step of each chart of Analytics, on the page and in each open answer, where it hides no text",
            guest: GuestKind::Shared(Start::Profile),
            run: a_chart_says_its_value_whole,
        },
        Scenario {
            id: "V189",
            name: "numbers-for-a-person",
            proves: "Home and Analytics say a large count in thousands, Home with the exact number under the pointer, Analytics says a long time in its two largest units, as `vapor stats` does, and Settings says that Files at once is only a limit",
            guest: GuestKind::Shared(Start::Profile),
            run: numbers_for_a_person,
        },
    ]
}

/// Gives the last weeks the numbers of today, so that each chart has a first
/// and a last step.
fn give_every_day_numbers(ctx: &Ctx) -> Result<(), Failure> {
    write_numbers(
        ctx,
        "WITH RECURSIVE day(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM day WHERE n < 30) \
         INSERT OR IGNORE INTO history SELECT profile, span, began - n * 86400000, counts \
         FROM history, day WHERE span = 3600;",
    )
}

/// Runs `change` on what the daemon counted, after a few files synced.
fn write_numbers(ctx: &Ctx, change: &str) -> Result<(), Failure> {
    ctx.guest.sh_ok(&format!(
        "for i in 1 2 3 4 5; do head -c 200000 /dev/urandom > ~/{LOCAL_ROOT}/photo-$i.jpg; done"
    ))?;
    wait_until(STATUS_TIMEOUT, "the files to sync", || {
        ctx.guest.succeeds(&format!(
            "test $(ls ~/{CLOUD_ROOT}/photo-*.jpg | wc -l) -eq 5"
        )) && ctx
            .status()
            .is_some_and(|status| status["queued"].as_u64() == Some(0))
    })?;
    // The daemon writes its numbers when it stops.
    ctx.vapor_ok("service stop")?;
    ctx.guest
        .sh_with_input(&format!("sqlite3 {STATISTICS}"), change)?;
    ctx.vapor_ok("service start").map(drop)
}

/// Fails unless the card of the step at `point` is whole in the window, with
/// its own ground at each of its sides: nothing lies over it, and nothing cuts
/// it. Gives the area of the card.
fn card_is_whole(ctx: &Ctx, point: [i64; 2], what: &str) -> Result<[i64; 4], Failure> {
    ui::point_at(ctx.guest, point)?;
    let [x, y, width, height] = ctx
        .app()
        .wait(
            CARD,
            None,
            READ_TIMEOUT,
            &format!("the card of {what}"),
            // Not the one of the step before.
            |card| {
                card.is_on_screen()
                    && card.area().is_ok_and(|[x, y, width, height]| {
                        (x..=x + width).contains(&point[0]) && y + height <= point[1]
                    })
            },
        )?
        .area()?;
    let [left, top, wide, high] = ctx.app().wait_for(MAIN_WINDOW, None)?.area()?;
    ensure!(
        x >= left && y >= top && x + width <= left + wide && y + height <= top + high,
        "the card of {what} is at {:?}, and the window at {:?}",
        [x, y, width, height],
        [left, top, wide, high]
    );
    // Next to its text, over it, and under it.
    let middle = y + height / 2;
    for place in [
        [x + 2, middle],
        [x + width - 3, middle],
        [x + 8, y + 2],
        [x + 8, y + height - 3],
    ] {
        wait_until(
            READ_TIMEOUT,
            &format!("the card of {what} to show at {place:?}"),
            || super::places::is_dark_at(ctx, place).unwrap_or(false),
        )?;
    }
    Ok([x, y, width, height])
}

fn a_chart_says_its_value_whole(ctx: &mut Ctx) -> Result<(), Failure> {
    give_every_day_numbers(ctx)?;
    ctx.open_main_window()?;
    let size = window_size(ctx)?;
    let shown = ctx
        .app()
        .resize_window(MAIN_WINDOW, [1, 1])
        .and_then(|_| look_at_each_chart(ctx));
    shown.and(resize_and_save(ctx, size))
}

fn look_at_each_chart(ctx: &mut Ctx) -> Result<(), Failure> {
    let window = Some(MAIN_WINDOW);
    ctx.app().click(SIDEBAR_ANALYTICS, window)?;
    ctx.app().click(&range("week"), window)?;
    let mut days = Vec::new();
    wait_until(READ_TIMEOUT, "Analytics to show seven days", || {
        days = ctx
            .app()
            .tree()
            .unwrap_or_default()
            .into_iter()
            .filter(|node| node.id.as_deref() == Some(DAY))
            .collect();
        days.len() == 7
    })?;
    for (what, day) in [("first-day", &days[0]), ("last-day", &days[6])] {
        card_is_whole(ctx, day.middle()?, what)?;
        ctx.shot(what)?;
    }
    // This chart is at the lower right of its tile, next to the edge of the
    // window, and its last bar is 22 points wide there.
    let [x, y, width, height] = ctx.app().wait_for(&tile("data"), window)?.area()?;
    card_is_whole(ctx, [x + width - 32, y + height - 30], "last-of-data")?;
    ctx.shot("last-of-data")?;
    // A guest is too young for a time from a save to the cloud, so these two
    // stand for the line and for the bars.
    // The line begins later than its chart: its first hours have no number.
    for (answer, ends) in [("impact", &["last"][..]), ("data", &["first", "last"])] {
        ctx.app().click(&tile(answer), window)?;
        ctx.app().wait_for(BACK, window)?;
        let [x, y, width, _] = ctx.app().wait_for(PAGE, window)?.area()?;
        let middle = y + PAGE_HEAD + 180;
        for end in ends {
            let place = match *end {
                "first" => x + CARD_EDGE,
                _ => x + width - CARD_EDGE,
            };
            let what = format!("{end}-of-{answer}-open");
            let [_, top, ..] = card_is_whole(ctx, [place, middle], &what)?;
            // The line under the large number stays free.
            let [_, line, _, height] = ctx.app().wait_for(DETAIL, window)?.area()?;
            ensure!(
                top >= line + height,
                "the card of {what} begins at {top}, and the line over it ends at {}",
                line + height
            );
            ctx.shot(&what)?;
        }
        ctx.app().click(BACK, window)?;
        ctx.app().wait_gone(BACK, window)?;
    }
    Ok(())
}

/// Six days ago Vapor ran for two hours and five minutes, and today it sent
/// more files than anybody reads digit by digit.
fn numbers_for_a_person(ctx: &mut Ctx) -> Result<(), Failure> {
    const SHORT: &str = "122k";
    const EXACT: &str = "122,480";
    write_numbers(
        ctx,
        "DELETE FROM history WHERE span = 3600 AND began < (SELECT max(newest.began) \
         FROM history newest WHERE newest.span = 3600 AND newest.profile = history.profile); \
         UPDATE history SET counts = json_set(counts, '$.u.a', 122480) \
         WHERE span = 3600 AND json_extract(counts, '$.u.a') > 0; \
         INSERT INTO history SELECT profile, span, began - 6 * 86400000, '{\"r\":7500000}' \
         FROM history WHERE span = 3600;",
    )?;
    let window = Some(MAIN_WINDOW);
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, window)?;
    let is_short = |node: &ui::Node| {
        [&node.title, &node.desc, &node.value]
            .into_iter()
            .flatten()
            .any(|text| text.contains(SHORT))
    };
    ctx.app().wait(
        "id=overview.today",
        window,
        STATUS_TIMEOUT,
        &format!("Home to say \"{SHORT}\", with \"{EXACT}\" under the pointer"),
        |node| is_short(node) && node.help.as_deref() == Some(EXACT),
    )?;
    ctx.shot("home")?;

    ctx.app().click(SIDEBAR_ANALYTICS, window)?;
    ctx.app().click(&range("week"), window)?;
    // Assistive tools hear what a click does in place of the exact number.
    ctx.app().wait(
        &tile("data"),
        window,
        READ_TIMEOUT,
        &format!("Analytics to say \"{SHORT}\""),
        is_short,
    )?;
    let sentence = ctx.copy.get("stats_verdict_ran_little_detail_format")?;
    // The daemon runs on, so the last unit can go up while the page is open.
    wait_until(READ_TIMEOUT, "Analytics to say how long Vapor ran", || {
        let seconds = ctx
            .vapor_ok("stats --json --range week")
            .ok()
            .and_then(|answer| serde_json::from_str::<serde_json::Value>(&answer).ok())
            .and_then(|stats| stats["verdict"]["values"]["seconds"].as_u64());
        let shown = ctx.app().wait_for(DETAIL, window);
        seconds.zip(shown.ok()).is_some_and(|(seconds, shown)| {
            let time = duration_text(Duration::from_secs(seconds));
            time.starts_with("2 h ") && shown.text() == sentence.replace("%@", &time)
        })
    })?;
    ctx.shot("analytics-week")?;

    ctx.open_settings(SettingsPage::Performance)?;
    ctx.wait_text(
        "id=settings.limit.concurrent-transfers.detail",
        window,
        "settings_limit_transfers_detail",
        READ_TIMEOUT,
    )?;
    ctx.shot("performance")
}
