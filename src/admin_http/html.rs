// SPDX-License-Identifier: AGPL-3.0-only
//! W923: the pages of the admin page, rendered on the server. No script, no
//! external resource; the only style sheet is `/style.css` from this server
//! (CSP `style-src 'self'`). Every value that is not a fixed text of this
//! file goes through [`esc`].

use crate::core_api::admin::{AdminOverview, PILOT_LIST_MAX, PilotDetail, PilotList, PilotQuery, PilotRow};
use chrono::{DateTime, Utc};
use std::fmt::Write;

/// Invisible format characters that change how the text around them shows
/// (mostly Unicode category Cf): direction marks, embeddings, overrides and
/// isolates, zero-width characters, word joiner and invisible operators,
/// variation selectors, fillers that render empty, the byte order mark,
/// interlinear annotation characters, tag characters.
pub fn invisible(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F
            | 0x1160
            | 0x17B4
            | 0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// HTML-escape text for element content and quoted attribute values.
/// Control characters become U+FFFD, so nothing a player
/// typed can change the page's structure. Invisible format characters
/// ([`invisible`]: text direction overrides and isolates, zero-width
/// characters, tags) are shown as `[U+XXXX]` (Nachtrag 1, W926), so a name
/// cannot pass for another pilot's name in the list.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push('\u{FFFD}'),
            c if invisible(c) => {
                let _ = write!(out, "[U+{:04X}]", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Escaped optional text, `-` when missing.
fn opt(s: &Option<String>) -> String {
    s.as_deref().map_or_else(|| "-".to_owned(), esc)
}

fn time(t: &DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

fn opt_time(t: &Option<DateTime<Utc>>) -> String {
    t.as_ref().map_or_else(|| "-".to_owned(), time)
}

fn opt_num<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| "-".to_owned(), |v| v.to_string())
}

/// Side code as shown (fixed words only; anything else is escaped).
fn side(s: &str) -> String {
    match s {
        "hsd" => "HSD".into(),
        "prf" => "PRF".into(),
        "rb" => "RB".into(),
        "jar" => "JAR".into(),
        "none" => "none".into(),
        other => esc(other),
    }
}

pub const STYLE: &str = "body{font-family:system-ui,sans-serif;margin:0;background:#15171a;color:#dde1e6}
header{background:#23272d;padding:.6em 1.2em;display:flex;gap:1.2em;align-items:center}
header a{color:#9ecbff;text-decoration:none}header .t{font-weight:600;color:#fff}
header form{margin-left:auto}main{padding:1em 1.2em;max-width:1200px}
table{border-collapse:collapse;margin:.6em 0 1.4em}td,th{border-bottom:1px solid #333a42;padding:.3em .7em;text-align:left}
th{color:#aab4bf;font-weight:500}a{color:#9ecbff}.on{color:#7ee07e;font-weight:600}.off{color:#ff8a7a;font-weight:600}
.note{color:#aab4bf;font-size:.9em}.flash{background:#203a24;border:1px solid #3c6e45;padding:.5em .8em;margin:.6em 0}
.err{background:#3a2020;border:1px solid #6e3c3c;padding:.5em .8em;margin:.6em 0}
button,input,select{font:inherit;padding:.25em .6em}.box{background:#1d2126;border:1px solid #333a42;padding:.8em 1em;margin:.8em 0}
";

/// The frame of every page. `nav` with the logout form only when signed in.
pub fn layout(title: &str, csrf: Option<&str>, body: &str) -> String {
    let nav = match csrf {
        Some(c) => format!(
            "<a href=\"/\">Overview</a><a href=\"/pilots\">Pilots</a>\
             <form method=\"post\" action=\"/logout\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
             <button type=\"submit\">Sign out</button></form>",
            esc(c)
        ),
        None => String::new(),
    };
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <title>{} - steelcore admin</title><link rel=\"stylesheet\" href=\"/style.css\"></head>\
         <body><header><span class=\"t\">steelcore admin</span>{nav}</header><main>{body}</main></body></html>",
        esc(title)
    )
}

pub fn login(message: Option<&str>) -> String {
    let msg = message.map(|m| format!("<p class=\"err\">{}</p>", esc(m))).unwrap_or_default();
    layout(
        "Sign in",
        None,
        &format!(
            "<h1>Sign in</h1>{msg}<form method=\"post\" action=\"/login\" class=\"box\">\
             <label>Admin token <input type=\"password\" name=\"token\" autocomplete=\"current-password\" \
             maxlength=\"256\" required autofocus></label> <button type=\"submit\">Sign in</button></form>\
             <p class=\"note\">The token is in the admin token file on the server.</p>"
        ),
    )
}

pub fn message(title: &str, text: &str) -> String {
    layout(title, None, &format!("<h1>{}</h1><p>{}</p>", esc(title), esc(text)))
}

pub fn overview(o: &AdminOverview, csrf: &str, flash: Option<&str>) -> String {
    let mut b = String::new();
    if let Some(f) = flash {
        let _ = write!(b, "<p class=\"flash\">{}</p>", esc(f));
    }
    let _ = write!(b, "<h1>Campaign</h1><table>");
    let _ = write!(b, "<tr><th>Database</th><td>{}</td></tr>", esc(&o.database));
    let season = o.season.as_ref().map_or_else(|| "-".to_owned(), |(n, at)| format!("{} (since {})", n, time(at)));
    let _ = write!(b, "<tr><th>Season</th><td>{season}</td></tr>");
    let _ = write!(
        b,
        "<tr><th>Round</th><td>{}{}</td></tr><tr><th>Turn</th><td>{} (ends {})</td></tr></table>",
        opt_num(o.round),
        o.season_round.map(|r| format!(" (round {r} of the season)")).unwrap_or_default(),
        opt_num(o.turn),
        opt_time(&o.turn_ends)
    );
    let _ = write!(b, "<h2>Pilots per side</h2><table><tr><th>Side</th><th>Pilots</th></tr>");
    let mut total = 0;
    for s in &o.sides {
        total += s.pilots;
        let _ = write!(b, "<tr><td>{}</td><td>{}</td></tr>", side(&s.side), s.pilots);
    }
    let _ = write!(b, "<tr><th>All</th><th>{total}</th></tr></table>");
    let (state, class, other, other_word) =
        if o.bot_fill { ("ON", "on", "off", "Switch bot fill off") } else { ("OFF", "off", "on", "Switch bot fill on") };
    let _ = write!(
        b,
        "<h2>Bot fill</h2><div class=\"box\"><p>Bot fill in this campaign: <span class=\"{class}\">{state}</span>\
         <span class=\"note\"> (last change {})</span></p>\
         <p class=\"note\">On: free places of a campaign battle are filled with bots planned by the server. \
         Off: the server answers every bot plan request with \"no bots\" and the host starts the battle without bots. \
         A change applies to the next plan request; battles already planned keep their plan.</p>\
         <form method=\"post\" action=\"/bot-fill\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <input type=\"hidden\" name=\"value\" value=\"{other}\"><button type=\"submit\">{other_word}</button></form></div>",
        opt_time(&o.bot_fill_changed),
        esc(csrf)
    );
    layout("Overview", Some(csrf), &b)
}

pub fn confirm_bot_fill(on: bool, csrf: &str) -> String {
    let (word, value) = if on { ("ON", "on") } else { ("OFF", "off") };
    let body = format!(
        "<h1>Confirm</h1><div class=\"box\"><p>Switch bot fill <strong>{word}</strong> for this campaign?</p>\
         <p class=\"note\">Applies to the next bot plan request. Battles already planned are not changed. \
         The change is written to the audit log.</p>\
         <form method=\"post\" action=\"/bot-fill\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <input type=\"hidden\" name=\"value\" value=\"{value}\"><input type=\"hidden\" name=\"confirm\" value=\"yes\">\
         <button type=\"submit\">Yes, switch {word}</button> <a href=\"/\">Cancel</a></form></div>",
        esc(csrf)
    );
    layout("Confirm", Some(csrf), &body)
}

fn rating(r: &Option<(f64, i32)>) -> String {
    r.map_or_else(|| "-".to_owned(), |(e, g)| format!("{e:.0} ({g})"))
}

fn pilot_cells(r: &PilotRow) -> String {
    format!(
        "<td><a href=\"/pilot/{}\">{}</a></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td>",
        r.player_id,
        opt(&r.gamertag),
        opt(&r.pilot_name),
        side(&r.side),
        rating(&r.rating),
        opt_num(r.sp_bound),
        r.vts,
        if r.banned { "banned" } else { "" }
    )
}

const PILOT_HEAD: &str = "<tr><th>Gamertag</th><th>Pilot</th><th>Side</th><th>Elo (battles)</th>\
    <th>SP account</th><th>VTs</th><th></th></tr>";

pub fn pilots(list: &PilotList, q: &PilotQuery, csrf: &str) -> String {
    let mut b = String::from("<h1>Pilots</h1><form method=\"get\" action=\"/pilots\" class=\"box\">");
    let _ = write!(
        b,
        "<label>Gamertag or pilot name <input type=\"search\" name=\"q\" maxlength=\"32\" value=\"{}\"></label> \
         <label>Side <select name=\"side\"><option value=\"\">all</option>",
        esc(&q.text)
    );
    for s in crate::campaign_core::admin_view::SIDES {
        let sel = if q.side.as_deref() == Some(s) { " selected" } else { "" };
        let _ = write!(b, "<option value=\"{s}\"{sel}>{}</option>", side(s));
    }
    let _ = write!(b, "</select></label> <button type=\"submit\">Search</button></form>");
    let _ = write!(
        b,
        "<p class=\"note\">{} pilot(s) found{}.</p><table>{PILOT_HEAD}",
        list.matched,
        if list.matched > PILOT_LIST_MAX { format!(", the first {PILOT_LIST_MAX} shown") } else { String::new() }
    );
    for r in &list.rows {
        let _ = write!(b, "<tr>{}</tr>", pilot_cells(r));
    }
    b.push_str("</table><p class=\"note\">Elo is the server's internal rating. SP account is the server-side \
                supply point bound.</p>");
    layout("Pilots", Some(csrf), &b)
}

pub fn pilot(d: &PilotDetail, csrf: &str) -> String {
    let r = &d.row;
    let title = r.gamertag.clone().or_else(|| r.pilot_name.clone()).unwrap_or_else(|| "Pilot".into());
    let mut b = format!("<h1>{}</h1><table>{PILOT_HEAD}<tr>{}</tr></table>", esc(&title), pilot_cells(r));
    let _ = write!(
        b,
        "<table><tr><th>Player id</th><td>{}</td></tr><tr><th>Identity suspended</th><td>{}</td></tr>\
         <tr><th>SP in last save</th><td>{}</td></tr>",
        r.player_id,
        if d.suspended { "yes" } else { "no" },
        opt_num(d.sp_saved)
    );
    match &d.account {
        Some(a) => {
            let _ = write!(
                b,
                "<tr><th>SP bound (server)</th><td>{}</td></tr><tr><th>Save waiting for a battle</th><td>{}</td></tr>\
                 <tr><th>Spent since that save</th><td>{}</td></tr><tr><th>Round bonus credited for round</th><td>{}</td></tr>\
                 <tr><th>Account updated</th><td>{}</td></tr>",
                a.bound,
                opt_num(a.pending_reported),
                a.pending_spent,
                opt_num(a.bonus_round),
                time(&a.updated)
            );
        }
        None => b.push_str("<tr><th>SP account</th><td>none yet</td></tr>"),
    }
    b.push_str("</table>");
    let _ = write!(b, "<h2>Garage ({} VT)</h2><table><tr><th>Type</th><th>VT</th><th>Serial</th><th>Side</th><th>State</th></tr>", d.garage.len());
    for g in &d.garage {
        let _ = write!(
            b,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            g.vt_type,
            opt(&g.name),
            g.serial,
            side(&g.side),
            if g.sortied { "sortied" } else { "in hangar" }
        );
    }
    b.push_str("</table>");
    if !d.vouchers.is_empty() {
        b.push_str("<h2>Vouchers held</h2><table><tr><th>Side</th><th>Tier</th><th>Expires</th></tr>");
        for v in &d.vouchers {
            let _ = write!(b, "<tr><td>{}</td><td>{}</td><td>{}</td></tr>", side(&v.side), esc(&v.tier), opt_time(&v.expires));
        }
        b.push_str("</table>");
    }
    b.push_str(
        "<h2>Last sorties</h2><table><tr><th>Sortie</th><th>Side</th><th>VT type</th><th>Round/turn</th><th>Map</th>\
         <th>Battle</th><th>Winner</th></tr>",
    );
    for s in &d.battles {
        let battle = match (&s.outcome, s.annulled) {
            (_, true) => "annulled".to_owned(),
            (Some(o), false) => esc(o),
            (None, false) if s.round.is_some() => "open".to_owned(),
            (None, false) => "no result".to_owned(),
        };
        let _ = write!(
            b,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}/{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            time(&s.sortied),
            side(&s.side),
            s.vt_type,
            opt_num(s.round),
            opt_num(s.turn),
            opt_num(s.map),
            battle,
            s.winner.as_deref().map_or_else(|| "-".to_owned(), side)
        );
    }
    b.push_str("</table><h2>Last audit rows</h2><table><tr><th>Time</th><th>Source</th><th>Action</th><th>Method</th>\
                <th>Outcome</th><th>Detail</th></tr>");
    for a in &d.audit {
        let detail = a.detail.as_deref().map(|d| d.chars().take(200).collect::<String>());
        let _ = write!(
            b,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            time(&a.at),
            esc(&a.source),
            esc(&a.action),
            opt(&a.method),
            opt(&a.outcome),
            opt(&detail)
        );
    }
    b.push_str("</table>");
    layout(&title, Some(csrf), &b)
}
