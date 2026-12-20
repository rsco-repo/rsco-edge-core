use crate::db::{query_one, query_rows};
use crate::util::{sha256_hex, HostBridge};
use rsco_proto::AssetBundle;
use worker::{Env, Headers, Response, Result};

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn wrap_doc(
    title: &str,
    view: &str,
    has_sid: bool,
    sub: &str,
    root_domain: &str,
    body_html: &str,
    nonce: &str,
    assets: AssetBundle,
    bridge: &dyn HostBridge,
) -> Result<Response> {
    let auth_flag = if has_sid { "1" } else { "0" };
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1.0\"><title>{t}</title><link rel=\"stylesheet\" href=\"{css}\"></head><body data-v=\"{v}\" data-a=\"{a}\" data-s=\"{s}\" data-d=\"{d}\"><div id=\"r\">{b}</div><script nonce=\"{n}\" src=\"{js}\" defer></script></body></html>",
        t = html_escape(title),
        css = assets.css_path,
        v = html_escape(view),
        a = auth_flag,
        s = html_escape(sub),
        d = html_escape(root_domain),
        b = body_html,
        n = html_escape(nonce),
        js = assets.js_path,
    );
    let mut resp = Response::from_html(html)?;
    let hdrs: &mut Headers = resp.headers_mut();
    bridge.apply_security_headers(hdrs, nonce, true)?;
    Ok(resp)
}

pub fn render_shell(
    sub: &str,
    path: &str,
    nonce: &str,
    root_domain: &str,
    has_sid: bool,
    user_email: &str,
    assets: AssetBundle,
    bridge: &dyn HostBridge,
) -> Result<Response> {
    let cls = assets.cls;
    let d = html_escape(root_domain);

    if sub == "auth" {
        let body = format!(
            "<main class=\"{aw}\"><section class=\"{ac}\"><div class=\"{ab}\"><span class=\"{mk}\">R</span><div><div class=\"{abt}\">RSCO Cloud</div><div class=\"{abs}\">Private Encrypted Business Suite</div></div></div><div class=\"{ah}\">Loading identity portal...</div></section></main>",
            aw = cls("u_auth_wrap"),
            ac = cls("u_auth_card"),
            ab = cls("u_brand"),
            mk = cls("u_mark"),
            abt = cls("u_brand_t"),
            abs = cls("u_brand_s"),
            ah = cls("u_sub"),
        );
        return wrap_doc("RSCO Accounts — Sign In", "auth", has_sid, sub, root_domain, &body, nonce, assets, bridge);
    }

    if sub == "@" || sub == "www" || sub.is_empty() {
        let action_btn = if has_sid {
            format!("<a class=\"{btn} {btnp}\" href=\"https://mail.{d}/inbox\">Open Suite ({})</a>", html_escape(user_email), btn = cls("u_btn"), btnp = cls("u_btn_p"))
        } else {
            format!("<a class=\"{btn}\" href=\"https://auth.{d}/signin?redirect=https%3A%2F%2Fmail.{d}%2Finbox\">Sign In</a><a class=\"{btn} {btnp}\" href=\"https://auth.{d}/signup?redirect=https%3A%2F%2Fmail.{d}%2F%3Fview%3Ddomains\">Start Free</a>", btn = cls("u_btn"), btnp = cls("u_btn_p"))
        };

        let header_html = format!(
            "<header class=\"{m_hdr}\">\
              <div class=\"{m_in}\">\
                <a class=\"{brand}\" href=\"/\"><span class=\"{mark}\">R</span><span>RSCO Cloud</span></a>\
                <nav class=\"{m_nav}\" aria-label=\"Primary\">\
                  <a class=\"{m_lnk}\" href=\"/#features\">Mail &amp; Calendar</a>\
                  <a class=\"{m_lnk}\" href=\"/#architecture\">CLI &amp; Security</a>\
                  <a class=\"{m_lnk}\" href=\"/#dns\">Free Custom Domains</a>\
                  <a class=\"{m_lnk}\" href=\"https://cal.{d}/\">Calendar</a>\
                  <a class=\"{m_lnk}\" href=\"/privacy\">Privacy</a>\
                  <a class=\"{m_lnk}\" href=\"/terms\">Terms</a>\
                </nav>\
                <div class=\"{m_act}\">{action_btn}</div>\
              </div>\
            </header>",
            m_hdr = cls("u_mhdr"),
            m_in = cls("u_min"),
            brand = cls("u_brand"),
            mark = cls("u_mark"),
            m_nav = cls("u_mnav"),
            m_lnk = cls("u_mlnk"),
            m_act = cls("u_mact"),
        );
        let footer_html = format!(
            "<footer class=\"{m_in}\" style=\"padding:2rem 0 3rem;border-top:1px solid var(--line);margin-top:2rem;display:flex;flex-wrap:wrap;justify-content:space-between;gap:1rem;font-size:13px;color:var(--mut)\">\
              <div><strong>RSCO Cloud</strong> · Verified Transactional &amp; Custom-Domain Workspace Email · Contact: <a href=\"mailto:hello@{d}\">hello@{d}</a></div>\
              <div style=\"display:flex;gap:1.25rem\">\
                <a href=\"/privacy\">Privacy Policy</a>\
                <a href=\"/terms\">Terms &amp; Anti-Spam Policy</a>\
                <a href=\"https://docs.{d}/\">Docs</a>\
                <a href=\"mailto:hello@{d}\">hello@{d}</a>\
              </div>\
            </footer>",
            m_in = cls("u_min"),
        );

        let clean_p = path.trim_end_matches('/');
        if clean_p == "/privacy" {
            let body = format!(
                "{header_html}<main class=\"{m_main}\"><article class=\"{card}\" style=\"max-width:860px;margin:0 auto;display:grid;gap:0.85rem\">\
                  <h1 class=\"{h1}\" style=\"font-size:1.75rem\">RSCO Cloud Privacy Policy</h1>\
                  <p class=\"{cp}\">Effective Date: December 20, 2026 · Privacy &amp; Deliverability Contact: <a href=\"mailto:hello@{d}\">hello@{d}</a></p>\
                  <h2 class=\"{ct}\">1. Consent &amp; Transactional Email Flows</h2>\
                  <p class=\"{cp}\">RSCO Cloud only dispatches email requested directly by verified account holders or workspace events: (a) 6-digit account verification OTP codes during sign-up at auth.{d}/signup, (b) password reset confirmations, (c) calendar booking invitations and confirmations on cal.{d}, (d) workspace task/approval notifications, and (e) user-initiated messages from verified domain owners.</p>\
                  <h2 class=\"{ct}\">2. Zero Unsolicited Bulk Mail</h2>\
                  <p class=\"{cp}\">Every organization signing up on {d} must confirm email ownership via OTP before activating messaging. Custom domains require DNS ownership TXT verification, 2048-bit DKIM signing, SPF alignment, and DMARC before external sending.</p>\
                  <h2 class=\"{ct}\">3. Automated Bounce, Complaint &amp; Suppression Handling</h2>\
                  <p class=\"{cp}\">Real-time Amazon SNS notifications for bounces, complaints, and rejections update our edge suppression registry immediately. Hard bounces and complaints are automatically suppressed and blocked from future delivery attempts.</p>\
                  <h2 class=\"{ct}\">4. Data Protection &amp; Removal</h2>\
                  <p class=\"{cp}\">All API transport uses AES-256-GCM encrypted binary frames. Mailboxes and attachments are encrypted at rest. Users may request export or deletion anytime by contacting <a href=\"mailto:hello@{d}\">hello@{d}</a>.</p>\
                </article></main>{footer_html}",
                m_main = cls("u_mmain"),
                card = cls("u_card"),
                h1 = cls("u_h1"),
                ct = cls("u_ct"),
                cp = cls("u_cp"),
            );
            return wrap_doc("Privacy Policy — RSCO Cloud", "landing", has_sid, sub, root_domain, &body, nonce, assets, bridge);
        }

        if clean_p == "/terms" || clean_p == "/anti-spam" {
            let body = format!(
                "{header_html}<main class=\"{m_main}\"><article class=\"{card}\" style=\"max-width:860px;margin:0 auto;display:grid;gap:0.85rem\">\
                  <h1 class=\"{h1}\" style=\"font-size:1.75rem\">Terms of Service &amp; Acceptable Use Policy</h1>\
                  <p class=\"{cp}\">Effective Date: December 20, 2026 · Abuse &amp; Support Desk: <a href=\"mailto:hello@{d}\">hello@{d}</a></p>\
                  <h2 class=\"{ct}\">1. Acceptable Email Use &amp; Zero Spam Policy</h2>\
                  <p class=\"{cp}\">RSCO Cloud enforces a zero-tolerance policy for unsolicited commercial email (spam), purchased lists, phishing, spoofing, or deceptive headers. All tenants must comply strictly with applicable anti-spam laws and AWS Acceptable Use Policy rules.</p>\
                  <h2 class=\"{ct}\">2. Domain Authentication &amp; Rate Controls</h2>\
                  <p class=\"{cp}\">Sending requires verified account ownership, cryptographic DKIM signatures, SPF, Custom MAIL FROM alignment, and DMARC policies. Automated edge rate limiters and bounce-rate monitors automatically suspend abusive accounts.</p>\
                  <h2 class=\"{ct}\">3. Bounce &amp; Complaint Enforcement</h2>\
                  <p class=\"{cp}\">Every hard bounce and complaint event is processed automatically via webhook and stored in tenant suppression lists to maintain high sender reputation.</p>\
                </article></main>{footer_html}",
                m_main = cls("u_mmain"),
                card = cls("u_card"),
                h1 = cls("u_h1"),
                ct = cls("u_ct"),
                cp = cls("u_cp"),
            );
            return wrap_doc("Terms & Anti-Spam Policy — RSCO Cloud", "landing", has_sid, sub, root_domain, &body, nonce, assets, bridge);
        }

        let body = format!(
            "{header_html}\
            <main class=\"{m_main}\">\
              <section class=\"{hero}\">\
                <div class=\"{hero_l}\">\
                  <span class=\"{pill}\">Free Unlimited Startup Suite • Custom Domains • CLI Managed • Encrypted Wire</span>\
                  <h1 class=\"{h1}\">Private Business Email, Calendar &amp; Workplace — Free Forever.</h1>\
                  <p class=\"{lead}\">Register any organization for free, connect your own custom domain or instant subdomain, provision unlimited team mailboxes, schedule meetings with shareable booking links, and automate everything via web console or native RSCO CLI.</p>\
                  <div class=\"{cta_row}\">\
                    <a class=\"{btn} {btnp} {btn_lg}\" href=\"https://auth.{d}/signup?redirect=https%3A%2F%2Fmail.{d}%2F%3Fview%3Ddomains\">Create Free Organization</a>\
                    <a class=\"{btn} {btn_lg}\" href=\"https://mail.{d}/inbox\">Launch Workspace</a>\
                  </div>\
                  <div class=\"{metrics}\">\
                    <div><strong>AES-256-GCM</strong><span>Zero-JSON encrypted binary wire</span></div>\
                    <div><strong>Unlimited Free</strong><span>Free custom domains &amp; subdomains</span></div>\
                    <div><strong>RSCO CLI + Web</strong><span>100% self-service setup &amp; control</span></div>\
                  </div>\
                </div>\
                <div class=\"{preview}\" aria-hidden=\"true\">\
                  <div class=\"{pv_bar}\"><span></span><span></span><span></span><strong>mail.{d}/inbox?org=startup</strong></div>\
                  <div class=\"{pv_grid}\">\
                    <div class=\"{pv_rail}\"><div class=\"{pv_cta}\">+ Compose</div><div class=\"{pv_item} {pv_on}\">Inbox <b>3</b></div><div class=\"{pv_item}\">Calendar</div><div class=\"{pv_item}\">Tasks</div><div class=\"{pv_item}\">Domains &amp; DNS</div><div class=\"{pv_item}\">RSCO CLI</div></div>\
                    <div class=\"{pv_list}\"><div class=\"{pv_row}\"><b>Domain Ready</b><span>Custom domain &amp; subdomain DNS wizard</span></div><div class=\"{pv_row}\"><b>Calendar &amp; Bookings</b><span>Timezone-safe grids &amp; shareable booking links</span></div><div class=\"{pv_row}\"><b>RSCO CLI (`rsco init`)</b><span>Authenticate &amp; provision everything from terminal</span></div></div>\
                  </div>\
                </div>\
              </section>\
              <section id=\"features\" class=\"{bento}\">\
                <article class=\"{card}\"><div class=\"{ct}\">Compact 3-Pane Business Mail</div><p class=\"{cp}\">Fast thread view, privacy-preserving HTML sanitization, encrypted file vault attachments, inbox filter rules, and multi-mailbox switching.</p></article>\
                <article id=\"dns\" class=\"{card}\"><div class=\"{ct}\">Free Custom Domains &amp; Subdomains</div><p class=\"{cp}\">Claim a free workspace subdomain instantly or onboard your own domain/subdomain with guided DNS steps and real-time verification.</p></article>\
                <article id=\"architecture\" class=\"{card}\"><div class=\"{ct}\">Complete Calendar &amp; Workplace</div><p class=\"{cp}\">Monthly/weekly calendar grid, public meeting booking pages, weighted task approvals, team docs, databases, and instant global search.</p></article>\
                <article class=\"{card}\"><div class=\"{ct}\">Full RSCO CLI &amp; AI Agents</div><p class=\"{cp}\">Sign in via terminal or browser approval to configure domains, mailboxes, mail, calendar, and agent workflows using the native RSCO CLI.</p></article>\
              </section>\
            </main>{footer_html}",
            btn = cls("u_btn"),
            btnp = cls("u_btn_p"),
            btn_lg = cls("u_btn_lg"),
            m_main = cls("u_mmain"),
            hero = cls("u_hero"),
            hero_l = cls("u_herol"),
            pill = cls("u_pill"),
            h1 = cls("u_h1"),
            lead = cls("u_lead"),
            cta_row = cls("u_cta_row"),
            metrics = cls("u_metrics"),
            preview = cls("u_pv"),
            pv_bar = cls("u_pvbar"),
            pv_grid = cls("u_pvgrid"),
            pv_rail = cls("u_pvrail"),
            pv_cta = cls("u_pvcta"),
            pv_item = cls("u_pvitem"),
            pv_on = cls("u_pvon"),
            pv_list = cls("u_pvlist"),
            pv_row = cls("u_pvrow"),
            bento = cls("u_bento"),
            card = cls("u_card"),
            ct = cls("u_ct"),
            cp = cls("u_cp"),
        );
        return wrap_doc("RSCO Cloud — Free Business Mail, Calendar & Workplace", "landing", has_sid, sub, root_domain, &body, nonce, assets, bridge);
    }

    let body = format!(
        "<div class=\"{app_shell}\">\
          <header class=\"{topbar}\"><div class=\"{brand}\"><span class=\"{mark}\">R</span><span>RSCO Cloud</span></div><span class=\"{sub_txt}\">Establishing encrypted wire channel ({})...</span></header>\
          <div class=\"{skel_grid}\"><aside class=\"{skel_rail}\"></aside><section class=\"{skel_pane}\"></section><section class=\"{skel_pane}\"></section></div>\
        </div>",
        html_escape(sub),
        app_shell = cls("u_app"),
        topbar = cls("u_top"),
        brand = cls("u_brand"),
        mark = cls("u_mark"),
        sub_txt = cls("u_sub"),
        skel_grid = cls("u_mail_shell"),
        skel_rail = cls("u_rail"),
        skel_pane = cls("u_listpane"),
    );
    wrap_doc("RSCO Cloud Workspace", "mail", has_sid, sub, root_domain, &body, nonce, assets, bridge)
}

pub fn render_booking_shell(
    slug: &str,
    nonce: &str,
    root_domain: &str,
    assets: AssetBundle,
    bridge: &dyn HostBridge,
) -> Result<Response> {
    let cls = assets.cls;
    let body = format!(
        "<main class=\"{m_main}\"><section class=\"{card}\"><h1 class=\"{ct}\">RSCO Scheduling — {}</h1><p class=\"{cp}\">Establishing encrypted channel for available slots...</p></section></main>",
        html_escape(slug),
        m_main = cls("u_mmain"),
        card = cls("u_card"),
        ct = cls("u_ct"),
        cp = cls("u_cp"),
    );
    wrap_doc("Schedule a Meeting — RSCO Calendar", "booking", false, slug, root_domain, &body, nonce, assets, bridge)
}

pub async fn render_nocode_site(
    env: &Env,
    subdomain: &str,
    path: &str,
    nonce: &str,
    assets: AssetBundle,
    bridge: &dyn HostBridge,
) -> Result<Response> {
    let cls = assets.cls;
    let db = env.d1("DB")?;
    let root_domain = env.var("ROOT_DOMAIN").map(|v| v.to_string()).unwrap_or_else(|_| "rsco.cc.cd".to_string());
    let Some(site) = query_one(&db, "SELECT id, title FROM nc_sites WHERE subdomain = ?1 AND published = 1 LIMIT 1", &[subdomain.into()]).await? else {
        return wrap_doc("Not Found", "site", false, "sites", &root_domain, &format!("<main class=\"{}\"><section class=\"{}\"><h1>Site not found</h1></section></main>", cls("u_mmain"), cls("u_card")), nonce, assets, bridge);
    };
    let sid = site.get_str("id").unwrap_or("");
    let site_title = site.get_str("title").unwrap_or("Site");
    let page = query_one(&db, "SELECT title, blocks_json FROM nc_pages WHERE site_id = ?1 AND path = ?2 AND published = 1 LIMIT 1", &[sid.into(), path.into()]).await?;

    let mut content = format!("<header class=\"{}\"><div class=\"{}\"><strong>{}</strong></div></header><main class=\"{}\">", cls("u_mhdr"), cls("u_min"), html_escape(site_title), cls("u_mmain"));
    if let Some(pg) = page {
        let ptitle = pg.get_str("title").unwrap_or(site_title);
        let blocks_raw = pg.get_str("blocks_json").unwrap_or("[]");
        let blocks: Vec<serde_json::Value> = serde_json::from_str(blocks_raw).unwrap_or_default();
        for blk in blocks {
            let h = blk.get("heading").and_then(|v| v.as_str()).unwrap_or(ptitle);
            let b = blk.get("body").and_then(|v| v.as_str()).unwrap_or("");
            content.push_str(&format!("<section class=\"{}\"><h1 class=\"{}\">{}</h1><p class=\"{}\">{}</p></section>", cls("u_card"), cls("u_ct"), html_escape(h), cls("u_cp"), html_escape(b)));
        }
    } else {
        content.push_str(&format!("<section class=\"{}\"><h1>Page not published</h1></section>", cls("u_card")));
    }
    content.push_str("</main>");
    wrap_doc(site_title, "site", false, "sites", &root_domain, &content, nonce, assets, bridge)
}

pub async fn render_public_share(
    env: &Env,
    token: &str,
    nonce: &str,
    assets: AssetBundle,
    bridge: &dyn HostBridge,
) -> Result<Response> {
    let cls = assets.cls;
    let db = env.d1("DB")?;
    let root_domain = env.var("ROOT_DOMAIN").map(|v| v.to_string()).unwrap_or_else(|_| "rsco.cc.cd".to_string());
    let tok_hash = sha256_hex(token.as_bytes());
    let Some(grant) = query_one(
        &db,
        "SELECT workspace_id, resource_type, resource_id, access_level FROM share_grants WHERE link_token_hash = ?1 LIMIT 1",
        &[tok_hash.into()],
    ).await? else {
        return wrap_doc("Invalid Share", "share", false, "share", &root_domain, &format!("<main class=\"{}\"><section class=\"{}\"><h1>Share link invalid or expired</h1></section></main>", cls("u_mmain"), cls("u_card")), nonce, assets, bridge);
    };

    let ws_id = grant.get_str("workspace_id").unwrap_or("");
    let rtype = grant.get_str("resource_type").unwrap_or("workspace");
    let items = match rtype {
        "tasks" => query_rows(&db, "SELECT title, status, progress_pct FROM tasks WHERE workspace_id = ?1 LIMIT 50", &[ws_id.into()]).await.unwrap_or_default(),
        "wiki" => query_rows(&db, "SELECT title, slug FROM wiki_pages WHERE workspace_id = ?1 LIMIT 50", &[ws_id.into()]).await.unwrap_or_default(),
        _ => query_rows(&db, "SELECT name, slug FROM workspaces WHERE id = ?1 LIMIT 1", &[ws_id.into()]).await.unwrap_or_default(),
    };

    let mut html = format!("<main class=\"{}\"><section class=\"{}\"><h1 class=\"{}\">Shared {} View</h1><ul class=\"{}\">", cls("u_mmain"), cls("u_card"), cls("u_ct"), html_escape(rtype), cls("u_cp"));
    for it in items {
        let label = it.get_str("title").or_else(|| it.get_str("name")).unwrap_or("Item");
        html.push_str(&format!("<li>{}</li>", html_escape(label)));
    }
    html.push_str("</ul></section></main>");
    wrap_doc("Shared Workspace Item", "share", false, "share", &root_domain, &html, nonce, assets, bridge)
}
