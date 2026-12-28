//! Debug-only, opt-in exercise of the real window and NSH recycling pool.
//! Run with PEAKMAIL_STRESS_SCROLL=1 and --demo 100000.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::ui::{self, Entity, ScrollStrategy, panes};
use crate::workspace::Workspace;
use nsh_core::element::next_frame;
use peakmail_core::InboxTab;

static FAILED: AtomicBool = AtomicBool::new(false);

pub fn failed() -> bool {
    FAILED.load(Ordering::Relaxed)
}

thread_local! {
    static ROWS: Cell<usize> = const { Cell::new(0) };
    static PANES: Cell<usize> = const { Cell::new(0) };
    static PANE_TIME: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

pub fn row() {
    ROWS.set(ROWS.get() + 1);
}

pub fn pane(elapsed: Duration) {
    PANES.set(PANES.get() + 1);
    PANE_TIME.set(PANE_TIME.get() + elapsed);
}

pub fn run(workspace: Entity<Workspace>) {
    ui::spawn_local(async move {
        let asked = |name| std::env::var_os(name).is_some();
        let outcome = if asked("PEAKMAIL_STRESS_READER") {
            reader(workspace).await
        } else if asked("PEAKMAIL_STRESS_TABS") {
            tabs(workspace).await
        } else {
            exercise(workspace).await
        };
        if let Err(e) = outcome {
            FAILED.store(true, Ordering::Relaxed);
            eprintln!("scroll-stress FAILED: {e}");
        }
        ui::with_app(|cx| cx.quit());
    })
    .detach();
}

async fn exercise(workspace: Entity<Workspace>) -> anyhow::Result<()> {
    let start = Instant::now();
    let (list, count) = loop {
        next_frame().await;
        let (list, count) = ui::with_app(|app| {
            workspace.update(app, |w, _| (w.list_scroll.clone(), w.perf.last_query_rows))
        })
        .ok_or_else(|| anyhow::anyhow!("window closed before list loaded"))?;
        if count > 0 && list.visible_range().is_some() {
            break (list, count);
        }
        anyhow::ensure!(start.elapsed() < Duration::from_secs(30), "list did not load");
    };
    anyhow::ensure!(count >= 1000, "use a larger demo");
    println!("scroll-stress loaded {count} rows");
    // Time-based motion keeps the same speed on high-refresh displays.
    // A short pause on either end gives the recording a clean loop.
    for _ in 0..60 {
        next_frame().await;
    }
    let start = Instant::now();
    let mut last = start;
    let mut intervals = Vec::with_capacity(1200);
    let mut furthest = 0;
    loop {
        next_frame().await;
        let now = Instant::now();
        intervals.push(now.duration_since(last));
        last = now;
        let t = (now.duration_since(start).as_secs_f32() / 7.).min(1.);
        let distance = 2800. * (1. - (std::f32::consts::TAU * t).cos());
        list.scroll_pixels(distance);
        if let Some((first, _)) = list.visible_range() {
            furthest = furthest.max(first);
        }
        if t >= 1. {
            break;
        }
    }
    intervals.sort_unstable();
    let n = intervals.len();
    println!(
        "scroll-stress smooth frames={n} hz={:.2} p95={:.2}ms max={:.2}ms over25={} furthest={furthest}",
        n as f64 / last.duration_since(start).as_secs_f64(),
        intervals[(n * 95 - 1) / 100].as_secs_f64() * 1000.,
        intervals[n - 1].as_secs_f64() * 1000.,
        intervals.iter().filter(|d| d.as_millis() >= 25).count()
    );
    anyhow::ensure!(furthest > 20, "pixel scroll did not advance");
    for _ in 0..30 {
        next_frame().await;
    }
    if std::env::var_os("PEAKMAIL_SCROLL_CLIP").is_some() {
        return Ok(());
    }
    for phase in ["scroll", "jump", "redraw", "cursor", "marked", "marked-redraw", "sort"] {
        if phase == "marked" {
            let started = Instant::now();
            ui::with_app(|app| workspace.update(app, |w, cx| w.select_all_messages(cx)));
            let apply = started.elapsed();
            next_frame().await;
            println!("scroll-stress select-all apply={apply:?} next_frame={:?}", started.elapsed());
            let selected = ui::with_app(|app| workspace.update(app, |w, _| {
                w.marked.len() == count && w.is_selected(0) && w.is_selected(count - 1)
            }));
            anyhow::ensure!(selected == Some(true), "Select All missed messages");
        }
        list.scroll_to_item(0, ScrollStrategy::Center);
        for _ in 0..12 {
            next_frame().await;
        }
        ROWS.set(0);
        PANES.set(0);
        PANE_TIME.set(Duration::ZERO);
        let mut times = Vec::new();
        let mut last = Instant::now();
        let mut target = None;
        let steps = if phase == "sort" { 10 } else { 120 };
        for i in 1..=steps {
            match phase {
                "redraw" | "marked-redraw" => {
                    ui::with_app(|app| workspace.update(app, |_, cx| cx.notify_panes(panes::LIST)));
                }
                "cursor" => {
                    ui::with_app(|app| workspace.update(app, |w, cx| w.select(i % 5, cx)));
                }
                "sort" => {
                    ui::with_app(|app| workspace.update(app, |w, cx| w.toggle_sort(cx)));
                }
                _ => {
                    let index = match phase {
                        "scroll" => i,
                        "jump" => (count - 1) * i / steps,
                        _ => count - 1 - i,
                    };
                    list.scroll_to_item(index, ScrollStrategy::Center);
                    target = Some(index);
                }
            }
            next_frame().await;
            let now = Instant::now();
            times.push(now.duration_since(last));
            last = now;
        }
        for _ in 0..6 {
            next_frame().await;
        }
        times.sort_unstable();
        let ms = |i: usize| times[i].as_secs_f64() * 1000.;
        println!(
            "scroll-stress {phase} steps={steps} p50={:.2}ms p95={:.2}ms max={:.2}ms over25={} rows={} panes={} pane_avg_us={} visible={:?}",
            ms(steps / 2),
            ms((steps * 95 - 1) / 100),
            ms(steps - 1),
            times.iter().filter(|d| d.as_millis() >= 25).count(),
            ROWS.get(),
            PANES.get(),
            PANE_TIME.get().as_micros() / PANES.get().max(1) as u128,
            list.visible_range()
        );
        if let Some(index) = target {
            anyhow::ensure!(
                list.visible_range().is_some_and(|(a, b)| a <= index && index <= b),
                "{phase} did not reach {index}"
            );
        }
    }
    // A jump followed immediately by a return to a row still on screen.
    list.scroll_to_item(0, ScrollStrategy::Center);
    for _ in 0..8 {
        next_frame().await;
    }
    list.scroll_to_item(count - 1, ScrollStrategy::Top);
    list.scroll_to_item(2, ScrollStrategy::Top);
    for _ in 0..8 {
        next_frame().await;
    }
    anyhow::ensure!(
        list.visible_range().is_some_and(|(a, b)| a <= 2 && 2 <= b),
        "stale scroll won the burst: {:?}",
        list.visible_range()
    );
    search(&workspace).await?;
    println!("scroll-stress OK");
    Ok(())
}

/// Types searches a letter at a time, at the speed of quick hands, and takes
/// each back to an empty box: how long after the last letter its answer is on
/// screen, and what the typing did to the frames.
async fn search(workspace: &Entity<Workspace>) -> anyhow::Result<()> {
    const TEXTS: [&str; 5] =
        ["postmortem", "invoice before friday", "from:ana budget", "is:unread security", "migration"];
    let mut frames = Vec::new();
    let mut answers = Vec::new();
    let mut restored = Vec::new();
    for round in 0..15 {
        let text = TEXTS[round % TEXTS.len()];
        let ends = (1..=text.len()).map(|end| &text[..end]).chain([""]);
        for typed in ends {
            let done = typed.is_empty() || typed.len() == text.len();
            let pressed = Instant::now();
            ui::with_app(|app| {
                workspace.update(app, |w, cx| {
                    w.search.update(cx, |search, cx| search.set_content(typed.to_string(), cx))
                })
            });
            let mut last = pressed;
            for frame in 1.. {
                next_frame().await;
                let now = Instant::now();
                frames.push(now.duration_since(last));
                last = now;
                let landed = ui::with_app(|app| {
                    workspace.update(app, |w, _| w.answered(typed))
                });
                if !done && frame == 5 {
                    break;
                }
                if done && landed == Some(true) {
                    if typed.is_empty() { &mut restored } else { &mut answers }.push(pressed.elapsed());
                    break;
                }
                anyhow::ensure!(pressed.elapsed() < Duration::from_secs(10), "no answer to {typed:?}");
            }
        }
    }
    for times in [&mut frames, &mut answers, &mut restored] {
        times.sort_unstable();
    }
    let ms = |times: &[Duration], part: usize| {
        times[(times.len() - 1) * part / 100].as_secs_f64() * 1000.
    };
    println!(
        "scroll-stress search answer_p50={:.0}ms answer_max={:.0}ms cleared_p50={:.0}ms cleared_max={:.0}ms \
         frames={} p95={:.2}ms max={:.2}ms over25={}",
        ms(&answers, 50),
        ms(&answers, 100),
        ms(&restored, 50),
        ms(&restored, 100),
        frames.len(),
        ms(&frames, 95),
        ms(&frames, 100),
        frames.iter().filter(|d| d.as_millis() >= 25).count(),
    );
    Ok(())
}

/// Goes round the tabs of an inbox, at a reader's pace and then as fast as
/// they can be pressed: when the rows of the new one are up, when all of them
/// are, what it did to the frames, and how much was drawn and worked for it.
///
/// Run with PEAKMAIL_STRESS_TABS=1 as well, and with `--db` on a copy of a
/// mailbox to try it on real mail.
async fn tabs(workspace: Entity<Workspace>) -> anyhow::Result<()> {
    let state = || {
        ui::with_app(|app| workspace.update(app, |w, _| w.tab_landed()))
            .ok_or_else(|| anyhow::anyhow!("window closed"))
    };
    let opened = Instant::now();
    while state()?.1.is_none() {
        next_frame().await;
        anyhow::ensure!(opened.elapsed() < Duration::from_secs(30), "list did not load");
    }
    // Whether the first message of the tab is the one in the reader.
    let read = || {
        ui::with_app(|app| {
            workspace.update(app, |w, _| {
                w.selected_envelope().map(|e| e.id) == w.open.as_ref().map(|open| open.envelope.id)
            })
        }) == Some(true)
    };
    smol::Timer::after(Duration::from_secs(2)).await;

    // What the frames asked for here cost by themselves.
    let (began, worked) = (Instant::now(), cpu_time());
    while began.elapsed() < Duration::from_secs(3) {
        next_frame().await;
        state()?;
    }
    println!("tab-stress still cpu_per_900ms={:.0}ms", (cpu_time() - worked).as_secs_f64() * 300.);

    for (phase, pause) in [("slow", 900), ("quick", 120)] {
        let (mut first, mut whole, mut frames, mut opened) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        ROWS.set(0);
        PANES.set(0);
        PANE_TIME.set(Duration::ZERO);
        let (began, worked) = (Instant::now(), cpu_time());
        let steps = 20;
        for step in 1..=steps {
            let tab = InboxTab::ALL[step % InboxTab::ALL.len()];
            let (before, _) = state()?;
            let pressed = Instant::now();
            ui::with_app(|app| workspace.update(app, |w, cx| w.set_tab(tab, cx)));
            let (mut last, mut up, mut all, mut open) = (pressed, None, None, None);
            while pressed.elapsed() < Duration::from_millis(pause) {
                next_frame().await;
                let now = Instant::now();
                frames.push(now.duration_since(last));
                last = now;
                let (revision, landed) = state()?;
                if up.is_none() && revision != before {
                    up = Some(pressed.elapsed());
                }
                if open.is_none() && up.is_some() && read() {
                    open = Some(pressed.elapsed());
                }
                if all.is_none() && landed == Some(tab) {
                    all = Some(pressed.elapsed());
                }
            }
            first.extend(up);
            whole.extend(all);
            opened.extend(open);
        }
        let (took, worked) = (began.elapsed(), cpu_time() - worked);
        for times in [&mut first, &mut whole, &mut frames, &mut opened] {
            times.sort_unstable();
        }
        let ms = |times: &[Duration], part: usize| match times.len() {
            0 => f64::NAN,
            n => times[(n - 1) * part / 100].as_secs_f64() * 1000.,
        };
        println!(
            "tab-stress {phase} first_p50={:.0}ms first_max={:.0}ms read_p50={:.0}ms read_max={:.0}ms whole={}/{steps} whole_p50={:.0}ms \
             frame_p95={:.1}ms frame_max={:.1}ms over25={} rows={} panes={} pane_ms={:.0} cpu_per_switch={:.0}ms of {:.0}ms",
            ms(&first, 50),
            ms(&first, 100),
            ms(&opened, 50),
            ms(&opened, 100),
            whole.len(),
            ms(&whole, 50),
            ms(&frames, 95),
            ms(&frames, 100),
            frames.iter().filter(|d| d.as_millis() >= 25).count(),
            ROWS.get(),
            PANES.get(),
            PANE_TIME.get().as_secs_f64() * 1000.,
            worked.as_secs_f64() * 1000. / steps as f64,
            took.as_secs_f64() * 1000. / steps as f64,
        );
    }
    rest(&workspace).await?;
    println!("tab-stress OK");
    Ok(())
}

/// Whatever needs more of a tab than its first page gets all of it.
async fn rest(workspace: &Entity<Workspace>) -> anyhow::Result<()> {
    type Ask = fn(&mut Workspace, &mut ui::Context<Workspace>);
    type Holds = fn(&Workspace) -> bool;
    let asks: [(&str, Ask, Holds); 4] = [
        ("scroll", |w, _| w.list_scroll.scroll_pixels(9_000.), |_| true),
        ("mark all", |w, cx| w.select_all_messages(cx), |w| w.all_marked()),
        ("end", |w, cx| w.to_last(cx), |w| w.selected + 1 == w.envelopes.len()),
        ("turn over", |w, cx| w.toggle_sort(cx), |w| {
            w.envelopes.get(0).map(|e| e.date) < w.envelopes.get(w.envelopes.len() - 1).map(|e| e.date)
        }),
    ];
    for (at, (what, ask, holds)) in asks.into_iter().enumerate() {
        let tab = [InboxTab::Promotions, InboxTab::Updates][at % 2];
        ui::with_app(|app| workspace.update(app, |w, cx| w.set_tab(tab, cx)));
        smol::Timer::after(Duration::from_millis(700)).await;
        let look = |then: Holds| {
            ui::with_app(|app| workspace.update(app, |w, _| (w.paged, w.envelopes.len(), then(w))))
                .ok_or_else(|| anyhow::anyhow!("window closed"))
        };
        let (paged, first, _) = look(holds)?;
        let asked = Instant::now();
        ui::with_app(|app| workspace.update(app, ask));
        loop {
            next_frame().await;
            let (paged, all, holds) = look(holds)?;
            if !paged && holds {
                println!("tab-stress rest {what:?} paged={} rows={first}..{all} in {}ms", first < all, asked.elapsed().as_millis());
                break;
            }
            anyhow::ensure!(asked.elapsed() < Duration::from_secs(5), "{what}: the rest did not come");
        }
        anyhow::ensure!(paged, "{what}: a tab was read whole before anything needed it");
    }
    Ok(())
}

/// The processor time this program has used, on all its threads.
#[cfg(windows)]
fn cpu_time() -> Duration {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::{GetCurrentProcess, GetProcessTimes}};
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is this process's own, and the four places outlive the call.
    unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) };
    let hundreds = |t: &FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Duration::from_nanos((hundreds(kernel) + hundreds(user)) * 100)
}

#[cfg(not(windows))]
fn cpu_time() -> Duration {
    Duration::ZERO
}

/// Moves the selection about faster than messages can be read, back to where
/// it was among other ways, and checks that the reader ends on the selected
/// message and never stays on another. The largest messages are half of it.
///
/// Run with PEAKMAIL_STRESS_READER=1 as well, and with `--db` on a copy of a
/// mailbox to try it on real mail: what it stops on is marked read.
async fn reader(workspace: Entity<Workspace>) -> anyhow::Result<()> {
    // Clocked rather than by frames: a covered window draws none.
    let tick = || smol::Timer::after(Duration::from_millis(8));
    let opened = Instant::now();
    let count = loop {
        tick().await;
        let rows = ui::with_app(|app| workspace.update(app, |w, _| w.perf.last_query_rows)).unwrap_or(0);
        if rows > 0 {
            break rows;
        }
        anyhow::ensure!(opened.elapsed() < Duration::from_secs(30), "list did not load");
    };
    let largest = ui::with_app(|app| {
        workspace.update(app, |w, _| {
            let mut rows: Vec<usize> = (0..count).collect();
            rows.sort_by_key(|&i| std::cmp::Reverse(w.envelopes.get(i).map_or(0, |e| e.size)));
            rows.truncate(200);
            rows
        })
    })
    .ok_or_else(|| anyhow::anyhow!("window closed"))?;

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let select = |row: usize| ui::with_app(|app| workspace.update(app, |w, cx| w.select(row, cx)));
    // Whether the reader has the selected message, and whether it has another.
    let state = || {
        ui::with_app(|app| {
            workspace.update(app, |w, _| {
                let selected = w.selected_envelope().map(|e| e.id);
                let open = w.open.as_ref().map(|open| open.envelope.id);
                (open == selected, open.is_some() && open != selected)
            })
        })
        .ok_or_else(|| anyhow::anyhow!("window closed"))
    };

    let (mut slowest, mut longest_other) = (Duration::ZERO, Duration::ZERO);
    let started = Instant::now();
    let mut rounds = 0;
    eprintln!("reader-stress begins, {count} rows");
    while started.elapsed() < Duration::from_secs(35) {
        let mut pick = || match random(2) {
            0 => largest[random(largest.len())],
            _ => random(count),
        };
        let (a, b, c) = (pick(), pick(), pick());
        let moves: &[usize] = match rounds % 4 {
            0 => &[a, b, a],
            1 => &[a, b, a, b],
            2 => &[a, b, c, b],
            _ => &[a],
        };
        for &row in moves {
            select(row);
            for _ in 0..random(4) {
                tick().await;
            }
        }
        let settled = Instant::now();
        loop {
            let (right, other) = state()?;
            if other {
                longest_other = longest_other.max(settled.elapsed());
            }
            if right {
                break;
            }
            anyhow::ensure!(settled.elapsed() < Duration::from_secs(20), "round {rounds}: never opened");
            tick().await;
        }
        slowest = slowest.max(settled.elapsed());
        // A load left over from an earlier move has this long to land on top.
        for _ in 0..6 {
            tick().await;
            anyhow::ensure!(state()?.0, "round {rounds}: replaced by another message");
        }
        rounds += 1;
    }
    eprintln!("reader-stress rounds={rounds} slowest={slowest:?} longest_other={longest_other:?}");
    Ok(())
}
