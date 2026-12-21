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

struct SeoMeta<'a> {
    title: &'a str,
    desc: &'a str,
    canonical: &'a str,
    indexable: bool,
    json_ld: Option<String>,
}

fn wrap_doc(
    seo: SeoMeta<'_>,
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
    let d = html_escape(root_domain);
    let robots = if seo.indexable { "index, follow" } else { "noindex, nofollow" };
    let og_img = format!("https://{d}/og-card.svg");
    let canonical_tag = if seo.canonical.is_empty() {
        String::new()
    } else {
        format!("<link rel=\"canonical\" href=\"{}\">", html_escape(seo.canonical))
    };
    let ld_tag = seo
        .json_ld
        .map(|ld| format!("<script nonce=\"{}\" type=\"application/ld+json\">{ld}</script>", html_escape(nonce)))
        .unwrap_or_default();

    let canonical_url = if seo.canonical.is_empty() {
        format!("https://{d}/")
    } else {
        seo.canonical.to_string()
    };
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head>\
        <meta charset=\"utf-8\">\
        <meta name=\"viewport\" content=\"width=device-width,initial-scale=1.0\">\
        <meta name=\"color-scheme\" content=\"light dark\">\
        <meta name=\"robots\" content=\"{robots}\">\
        <title>{t}</title>\
        <meta name=\"description\" content=\"{desc}\">\
        {canonical_tag}\
        <link rel=\"icon\" href=\"/favicon.svg\" type=\"image/svg+xml\">\
        <link rel=\"manifest\" href=\"/site.webmanifest\">\
        <meta property=\"og:type\" content=\"website\">\
        <meta property=\"og:site_name\" content=\"RSCO Cloud\">\
        <meta property=\"og:title\" content=\"{t}\">\
        <meta property=\"og:description\" content=\"{desc}\">\
        <meta property=\"og:url\" content=\"{canon}\">\
        <meta property=\"og:image\" content=\"{og_img}\">\
        <meta name=\"twitter:card\" content=\"summary_large_image\">\
        <meta name=\"twitter:title\" content=\"{t}\">\
        <meta name=\"twitter:description\" content=\"{desc}\">\
        <link rel=\"stylesheet\" href=\"{css}\">\
        {ld_tag}\
        </head>\
        <body data-v=\"{v}\" data-a=\"{a}\" data-s=\"{s}\" data-d=\"{d}\">\
        <div id=\"r\">{b}</div>\
        <script nonce=\"{n}\" src=\"{js}\" defer></script>\
        </body></html>",
        t = html_escape(seo.title),
        desc = html_escape(seo.desc),
        canon = html_escape(&canonical_url),
        og_img = html_escape(&og_img),
        css = assets.css_path,
        v = html_escape(view),
        a = auth_flag,
        s = html_escape(sub),
        b = body_html,
        n = html_escape(nonce),
        js = assets.js_path,
    );
    let mut resp = Response::from_html(html)?;
    let hdrs: &mut Headers = resp.headers_mut();
    bridge.apply_security_headers(hdrs, nonce, true)?;
    if seo.indexable {
        let _ = hdrs.set("Cache-Control", "public, max-age=300");
    }
    Ok(resp)
}

fn landing_header_and_footer(
    d: &str,
    has_sid: bool,
    user_email: &str,
    cls: fn(&str) -> &'static str,
) -> (String, String) {
    let action_btn = if has_sid {
        format!(
            "<a class=\"{btn} {btnp}\" href=\"https://mail.{d}/inbox\">Open Suite ({})</a>",
            html_escape(user_email),
            btn = cls("u_btn"),
            btnp = cls("u_btn_p")
        )
    } else {
        format!(
            "<a class=\"{btn}\" href=\"https://auth.{d}/signin?redirect=https%3A%2F%2Fmail.{d}%2Finbox\">Sign In</a>\
            <a class=\"{btn} {btnp}\" href=\"https://auth.{d}/signup?redirect=https%3A%2F%2Fmail.{d}%2Fdomains\">Start Free</a>",
            btn = cls("u_btn"),
            btnp = cls("u_btn_p")
        )
    };

    let header_html = format!(
        "<header class=\"{m_hdr}\">\
          <div class=\"{m_in}\">\
            <a class=\"{brand}\" href=\"/\"><span class=\"{mark}\" aria-hidden=\"true\">R</span><span>RSCO Cloud</span></a>\
            <nav class=\"{m_nav}\" aria-label=\"Primary Navigation\">\
              <a class=\"{m_lnk}\" href=\"/features\">Platform</a>\
              <a class=\"{m_lnk}\" href=\"/security\">Security</a>\
              <a class=\"{m_lnk}\" href=\"/pricing\">Pricing</a>\
              <a class=\"{m_lnk}\" href=\"https://cal.{d}/\">Calendar</a>\
              <a class=\"{m_lnk}\" href=\"https://docs.{d}/\">Docs</a>\
            </nav>\
            <div class=\"{m_act}\">\
              <button type=\"button\" class=\"{btn} {btnsm}\" data-theme-toggle=\"1\" aria-label=\"Toggle color theme\">Theme</button>\
              {action_btn}\
            </div>\
          </div>\
        </header>",
        m_hdr = cls("u_mhdr"),
        m_in = cls("u_min"),
        brand = cls("u_brand"),
        mark = cls("u_mark"),
        m_nav = cls("u_mnav"),
        m_lnk = cls("u_mlnk"),
        m_act = cls("u_mact"),
        btn = cls("u_btn"),
        btnsm = cls("u_btn_sm"),
    );

    let footer_html = format!(
        "<footer class=\"{mfooter}\">\
          <div class=\"{mfooter_grid}\">\
            <div>\
              <a class=\"{brand}\" href=\"/\"><span class=\"{mark}\" aria-hidden=\"true\">R</span><span>RSCO Cloud</span></a>\
              <p class=\"{cp}\" style=\"margin-top:0.75rem\">Zero-fee startup workplace unifying custom-domain business mail, team calendars, booking links, sprints, no-code portals, CLI automation, and hardware-bound encryption.</p>\
              <p class=\"{sub}\" style=\"margin-top:0.75rem\">Deliverability &amp; Support: <a href=\"mailto:hello@{d}\">hello@{d}</a></p>\
            </div>\
            <div>\
              <h3>Product</h3>\
              <ul>\
                <li><a href=\"/features\">Business Email &amp; DNS</a></li>\
                <li><a href=\"https://cal.{d}/\">Calendar &amp; Booking Pages</a></li>\
                <li><a href=\"https://app.{d}/\">Workplace &amp; Sprints</a></li>\
                <li><a href=\"/pricing\">Startup Free Plan</a></li>\
              </ul>\
            </div>\
            <div>\
              <h3>Security &amp; Dev</h3>\
              <ul>\
                <li><a href=\"/security\">Hardware Key Attestation</a></li>\
                <li><a href=\"https://docs.{d}/\">Encrypted Platform Docs</a></li>\
                <li><a href=\"https://mcp.{d}/mcp\">AI Agent MCP Endpoint</a></li>\
                <li><a href=\"https://admin.{d}/domains\">DNS Setup Wizard</a></li>\
              </ul>\
            </div>\
            <div>\
              <h3>Trust &amp; Legal</h3>\
              <ul>\
                <li><a href=\"/privacy\">Privacy Policy</a></li>\
                <li><a href=\"/terms\">Terms &amp; Anti-Spam Policy</a></li>\
                <li><a href=\"/sitemap.xml\">Sitemap</a></li>\
                <li><a href=\"mailto:hello@{d}\">hello@{d}</a></li>\
              </ul>\
            </div>\
          </div>\
        </footer>",
        mfooter = cls("u_mfooter"),
        mfooter_grid = cls("u_mfooter_grid"),
        brand = cls("u_brand"),
        mark = cls("u_mark"),
        cp = cls("u_cp"),
        sub = cls("u_sub"),
    );

    (header_html, footer_html)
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
            "<main class=\"{aw}\"><section class=\"{ac}\"><div class=\"{ab}\"><span class=\"{mk}\">R</span><div><div class=\"{abt}\">RSCO Cloud</div><div class=\"{abs}\">Hardware-Bound Identity Gateway</div></div></div><div class=\"{ah}\">Initializing encrypted authentication channel...</div></section></main>",
            aw = cls("u_auth_wrap"),
            ac = cls("u_auth_card"),
            ab = cls("u_brand"),
            mk = cls("u_mark"),
            abt = cls("u_brand_t"),
            abs = cls("u_brand_s"),
            ah = cls("u_sub"),
        );
        return wrap_doc(
            SeoMeta {
                title: "Sign In — RSCO Cloud",
                desc: "Hardware-attested authentication gateway for RSCO Cloud Business Mail, Calendar, and Workplace.",
                canonical: "",
                indexable: false,
                json_ld: None,
            },
            "auth",
            has_sid,
            sub,
            root_domain,
            &body,
            nonce,
            assets,
            bridge,
        );
    }

    if sub == "@" || sub == "www" || sub.is_empty() {
        let (header_html, footer_html) = landing_header_and_footer(&d, has_sid, user_email, cls);
        let clean_p = path.trim_end_matches('/');

        if clean_p == "/privacy" {
            let body = format!(
                "{header_html}<main class=\"{m_main}\"><article class=\"{card}\" style=\"max-width:860px;margin:0 auto\">\
                  <h1 class=\"{h1}\" style=\"font-size:clamp(1.6rem,2.4vw,2.15rem);max-inline-size:none\">RSCO Cloud Privacy Policy</h1>\
                  <p class=\"{cp}\">Effective Date: December 20, 2026 · Privacy &amp; Deliverability Desk: <a href=\"mailto:hello@{d}\">hello@{d}</a></p>\
                  <h2 class=\"{ct}\">1. Consent &amp; Transactional Email Flows</h2>\
                  <p class=\"{cp}\">RSCO Cloud dispatches email strictly in response to verified user actions: (a) 6-digit account verification OTPs at auth.{d}/signup, (b) password reset confirmations, (c) calendar invitations &amp; public booking confirmations via cal.{d}, (d) workspace task/approval alerts, and (e) user-initiated correspondence from DNS-authenticated domains.</p>\
                  <h2 class=\"{ct}\">2. Zero Unsolicited Bulk Email</h2>\
                  <p class=\"{cp}\">Every tenant organization verifies account email ownership via OTP before activation, and every custom domain completes TXT ownership, 2048-bit DKIM, SPF alignment, and DMARC checks prior to external delivery.</p>\
                  <h2 class=\"{ct}\">3. Automated Bounce, Complaint &amp; Suppression Handling</h2>\
                  <p class=\"{cp}\">Real-time SNS webhooks record bounce, complaint, and rejection telemetry immediately in encrypted edge suppression registries. Hard bounces and complaints are suppressed automatically before future sends.</p>\
                  <h2 class=\"{ct}\">4. Data Encryption &amp; Deletion</h2>\
                  <p class=\"{cp}\">API transport uses ECDH P-256 + AES-256-GCM binary frames bound to non-extractable WebCrypto hardware keys. Export or erase workspace data anytime via <a href=\"mailto:hello@{d}\">hello@{d}</a>.</p>\
                </article></main>{footer_html}",
                m_main = cls("u_mmain"),
                card = cls("u_card"),
                h1 = cls("u_h1"),
                ct = cls("u_ct"),
                cp = cls("u_cp"),
            );
            return wrap_doc(
                SeoMeta {
                    title: "Privacy Policy — RSCO Cloud",
                    desc: "How RSCO Cloud handles user consent, transactional email verification, automated bounce suppression, and encrypted data protection.",
                    canonical: &format!("https://{d}/privacy"),
                    indexable: true,
                    json_ld: None,
                },
                "landing",
                has_sid,
                sub,
                root_domain,
                &body,
                nonce,
                assets,
                bridge,
            );
        }

        if clean_p == "/terms" || clean_p == "/anti-spam" {
            let body = format!(
                "{header_html}<main class=\"{m_main}\"><article class=\"{card}\" style=\"max-width:860px;margin:0 auto\">\
                  <h1 class=\"{h1}\" style=\"font-size:clamp(1.6rem,2.4vw,2.15rem);max-inline-size:none\">Terms of Service &amp; Acceptable Use Policy</h1>\
                  <p class=\"{cp}\">Effective Date: December 20, 2026 · Abuse &amp; Support Contact: <a href=\"mailto:hello@{d}\">hello@{d}</a></p>\
                  <h2 class=\"{ct}\">1. Zero Spam &amp; Transactional Integrity</h2>\
                  <p class=\"{cp}\">RSCO Cloud maintains strict zero tolerance for unsolicited commercial email, purchased recipient lists, phishing, deceptive headers, or spoofed identities. Every tenant agrees to strict compliance with global anti-spam standards.</p>\
                  <h2 class=\"{ct}\">2. Cryptographic Sender Authentication</h2>\
                  <p class=\"{cp}\">External email requires verified account ownership, 2048-bit DKIM signing, Custom MAIL FROM SPF alignment, and DMARC enforcement. Edge rate limiters protect sender reputation.</p>\
                  <h2 class=\"{ct}\">3. Automated Suppression Enforcement</h2>\
                  <p class=\"{cp}\">All bounce and complaint notifications write to persistent suppression lists automatically, protecting deliverability across all tenants.</p>\
                </article></main>{footer_html}",
                m_main = cls("u_mmain"),
                card = cls("u_card"),
                h1 = cls("u_h1"),
                ct = cls("u_ct"),
                cp = cls("u_cp"),
            );
            return wrap_doc(
                SeoMeta {
                    title: "Terms & Anti-Spam Policy — RSCO Cloud",
                    desc: "Acceptable use policy, anti-spam enforcement, cryptographic authentication, and bounce suppression standards for RSCO Cloud.",
                    canonical: &format!("https://{d}/terms"),
                    indexable: true,
                    json_ld: None,
                },
                "landing",
                has_sid,
                sub,
                root_domain,
                &body,
                nonce,
                assets,
                bridge,
            );
        }

        if clean_p == "/features" || clean_p == "/pricing" || clean_p == "/security" {
            let (title, desc, h1_txt, sub_p, cards_html) = if clean_p == "/pricing" {
                (
                    "Free Startup Workplace Pricing — RSCO Cloud",
                    "Unlimited seats, custom domains, mailboxes, calendar booking pages, and CLI automation free for startups on RSCO Cloud.",
                    "Transparent Free Infrastructure for Startups.",
                    "Zero per-inbox taxes. Add unlimited domains, team seats, mailboxes, calendar booking links, and workspace apps cleanly.",
                    format!(
                        "<div class=\"{bento_outer}\"><div class=\"{bento}\">\
                          <article class=\"{bi} {bw}\"><span class=\"{bdg} {bdg_ok}\">Forever Free Core</span><h2 class=\"{ct}\">Unlimited Startup Suite · $0 / seat</h2><p class=\"{cp}\">Unlimited organizations, custom domains, team mailboxes, catch-all routing, calendar booking pages, tasks, sprint tracking, team wiki, no-code portals, CLI, and MCP.</p></article>\
                          <article class=\"{bi} {bw}\"><span class=\"{bdg}\">Dedicated Zero-Trust Edge</span><h2 class=\"{ct}\">Direct Pass-Through Cloud Vault &amp; Relay</h2><p class=\"{cp}\">Attachments archive directly into private encrypted cloud object vaults with automatic 90-day lifecycle compression and always-free DynamoDB + ARM64 search indexing.</p></article>\
                        </div></div>",
                        bento_outer = cls("u_bento_outer"),
                        bento = cls("u_bento"),
                        bi = cls("u_bento_item"),
                        bw = cls("u_bento_wide"),
                        bdg = cls("u_bdg"),
                        bdg_ok = cls("u_bdg_ok"),
                        ct = cls("u_ct"),
                        cp = cls("u_cp"),
                    ),
                )
            } else if clean_p == "/security" {
                (
                    "Zero-Trust Hardware Security — RSCO Cloud",
                    "ECDH P-256 encrypted binary RPC, non-extractable ECDSA P-256 IndexedDB device keys, and instant anti-cloning revocation.",
                    "Cryptographic Session & Edge Zero-Trust Security.",
                    "Even copying every cookie and storage item to another browser fails non-extractable hardware key verification and triggers global family revocation.",
                    format!(
                        "<div class=\"{bento_outer}\"><div class=\"{bento}\">\
                          <article class=\"{bi} {bw}\"><h2 class=\"{ct}\">1. Zero-JSON Encrypted Binary Wire (/k &amp; /x)</h2><p class=\"{cp}\">Every API call negotiates ephemeral ECDH P-256 keys (HKDF-SHA256) and seals structured opcodes inside authenticated AES-256-GCM binary frames with anti-replay timestamps.</p></article>\
                          <article class=\"{bi} {bw}\"><h2 class=\"{ct}\">2. Non-Extractable ECDSA P-256 Device Keys</h2><p class=\"{cp}\">Browsers generate private keys directly inside IndexedDB hardware-backed WebCrypto containers. Sibling portals attest per-origin keys through auth.{d}/attest before access.</p></article>\
                        </div></div>",
                        bento_outer = cls("u_bento_outer"),
                        bento = cls("u_bento"),
                        bi = cls("u_bento_item"),
                        bw = cls("u_bento_wide"),
                        ct = cls("u_ct"),
                        cp = cls("u_cp"),
                    ),
                )
            } else {
                (
                    "Features: Business Mail, Custom DNS, Calendar & CLI — RSCO Cloud",
                    "Explore RSCO Cloud multi-domain inbox, instant subdomain claims, timezone calendar booking links, workplace sprints, and native Rust CLI.",
                    "One Minimalist Workplace for Mail, DNS, Scheduling & Dev.",
                    "Built for clarity and focus: a compact, breathable edge control plane instead of bloated enterprise sprawl.",
                    format!(
                        "<div class=\"{bento_outer}\"><div class=\"{bento}\">\
                          <article class=\"{bi}\"><h2 class=\"{ct}\">3-Pane Business Mail</h2><p class=\"{cp}\">Custom domains, catch-all routing, alias rules, zero-tracking email body sanitization, and encrypted attachments.</p></article>\
                          <article class=\"{bi}\"><h2 class=\"{ct}\">Calendar &amp; /book/&lt;slug&gt;</h2><p class=\"{cp}\">Interactive month grid, conflict detection, guest invites, and public zero-login booking pages.</p></article>\
                          <article class=\"{bi}\"><h2 class=\"{ct}\">RSCO CLI &amp; 26-Tool MCP</h2><p class=\"{cp}\">Run `rsco init` from terminal or connect AI agents to manage mail, tasks, guidelines, and workspace memory.</p></article>\
                        </div></div>",
                        bento_outer = cls("u_bento_outer"),
                        bento = cls("u_bento"),
                        bi = cls("u_bento_item"),
                        ct = cls("u_ct"),
                        cp = cls("u_cp"),
                    ),
                )
            };

            let body = format!(
                "{header_html}<div class=\"{lbg}\"><main class=\"{m_main}\">\
                  <section class=\"{hb}\">\
                    <span class=\"{pill}\">RSCO Cloud Platform Architecture</span>\
                    <h1 class=\"{h1}\">{h1_txt}</h1>\
                    <p class=\"{lead}\">{sub_p}</p>\
                    <div class=\"{cta_row}\">\
                      <a class=\"{btn} {btnp} {btnlg}\" href=\"https://auth.{d}/signup\">Start Free Organization</a>\
                      <a class=\"{btn} {btnlg}\" href=\"https://docs.{d}/\">Read Documentation</a>\
                    </div>\
                  </section>\
                  {cards_html}\
                </main></div>{footer_html}",
                lbg = cls("u_landing_bg"),
                m_main = cls("u_mmain"),
                hb = cls("u_hero_band"),
                pill = cls("u_pill"),
                h1 = cls("u_h1"),
                lead = cls("u_lead"),
                cta_row = cls("u_cta_row"),
                btn = cls("u_btn"),
                btnp = cls("u_btn_p"),
                btnlg = cls("u_btn_lg"),
            );
            return wrap_doc(
                SeoMeta {
                    title,
                    desc,
                    canonical: &format!("https://{d}{clean_p}"),
                    indexable: true,
                    json_ld: None,
                },
                "landing",
                has_sid,
                sub,
                root_domain,
                &body,
                nonce,
                assets,
                bridge,
            );
        }

        // Primary Home SEO Landing Page (Big, Breathable, ReactBits-Inspired, Zero Bloat)
        let json_ld = format!(
            r#"[{{"@context":"https://schema.org","@type":"Organization","name":"RSCO Cloud","url":"https://{d}/","email":"hello@{d}","sameAs":["https://github.com/rsco-repo"]}},{{"@context":"https://schema.org","@type":"SoftwareApplication","name":"RSCO Cloud Workplace","applicationCategory":"BusinessApplication","operatingSystem":"Web, Linux, macOS, Windows","offers":{{"@type":"Offer","price":"0","priceCurrency":"USD"}},"featureList":["Custom-domain business email","Automated DKIM, SPF, DMARC DNS verification","Team calendar and public booking pages","Hardware-bound ECDSA P-256 session security","Native Rust CLI and 26-tool MCP server"]}},{{"@context":"https://schema.org","@type":"FAQPage","mainEntity":[{{"@type":"Question","name":"Is RSCO Cloud genuinely free for startups with custom domains?","acceptedAnswer":{{"@type":"Answer","text":"Yes. Creating organizations, connecting custom domains or instant subdomains, provisioning team mailboxes, using calendars and public booking pages, and running the native RSCO CLI carry $0 per-seat platform fees."}}}},{{"@type":"Question","name":"How does RSCO protect copied session cookies against hijacking?","acceptedAnswer":{{"@type":"Answer","text":"Every sign-in binds a non-extractable ECDSA P-256 hardware key in IndexedDB alongside strict User-Agent and IP-prefix checks. Copied cookies fail frame signature attestation and trigger global Sentinel session revocation."}}}},{{"@type":"Question","name":"Which email authentication standards are automated?","acceptedAnswer":{{"@type":"Answer","text":"RSCO Cloud provisions 2048-bit RSA DKIM signing keys, custom bounce MAIL FROM domains, aligned SPF records, DMARC enforcement, and live SNS bounce/complaint suppression webhooks."}}}}]}}]"#
        );

        let cli_snip = "cargo install --git https://github.com/rsco-repo/rsco-cli.git && rsco init";

        let body = format!(
            "{header_html}\
            <div class=\"{lbg}\">\
            <main class=\"{m_main}\">\
              <section class=\"{hb} {hanim}\">\
                <span class=\"{pill}\">Free Unlimited Startup Suite · Encrypted Binary Wire · CLI &amp; MCP Ready</span>\
                <h1 class=\"{h1}\">Private <span class=\"{h1g}\">Business Mail</span>, Calendar &amp; Zero-Trust Workplace.</h1>\
                <p class=\"{lead}\">Run unlimited custom-domain mailboxes, timezone-safe booking links, project sprints, team wikis, and no-code portals inside one clean, minimalist edge control plane — free for startups and protected against session cloning by hardware WebCrypto keys.</p>\
                <div class=\"{cta_row}\">\
                  <a class=\"{btn} {btnp} {btnlg}\" href=\"https://auth.{d}/signup?redirect=https%3A%2F%2Fmail.{d}%2Fdomains\">Create Free Organization</a>\
                  <a class=\"{btn} {btnlg}\" href=\"https://mail.{d}/inbox\">Launch Workspace</a>\
                  <button type=\"button\" class=\"{btn} {btnlg}\" data-copy=\"{cli_snip}\">Copy CLI Setup</button>\
                </div>\
                <div class=\"{metrics}\">\
                  <div class=\"{mcell}\"><strong>$0 / seat</strong><span>Unlimited domains &amp; mailboxes</span></div>\
                  <div class=\"{mcell}\"><strong>AES-256-GCM</strong><span>Zero-JSON binary transport</span></div>\
                  <div class=\"{mcell}\"><strong>ECDSA P-256</strong><span>Anti-clone hardware key binding</span></div>\
                  <div class=\"{mcell}\"><strong>2048-bit DKIM</strong><span>Custom MAIL FROM + DMARC</span></div>\
                </div>\
                <div class=\"{frame}\">\
                  <div class=\"{pv}\">\
                    <div class=\"{pvbar}\">\
                      <div class=\"{pvdots}\" aria-hidden=\"true\"><span></span><span></span><span></span><code data-pv-url=\"1\">mail.{d}/inbox?org=startup</code></div>\
                      <div class=\"{pvtabs}\" role=\"tablist\" aria-label=\"Interactive Platform Preview\">\
                        <button type=\"button\" role=\"tab\" class=\"{pvtab}\" data-pv-tab=\"mail\" aria-selected=\"true\">Mail Suite</button>\
                        <button type=\"button\" role=\"tab\" class=\"{pvtab}\" data-pv-tab=\"dns\" aria-selected=\"false\">Domains &amp; DNS</button>\
                        <button type=\"button\" role=\"tab\" class=\"{pvtab}\" data-pv-tab=\"cal\" aria-selected=\"false\">Calendar</button>\
                        <button type=\"button\" role=\"tab\" class=\"{pvtab}\" data-pv-tab=\"cli\" aria-selected=\"false\">CLI &amp; MCP</button>\
                      </div>\
                    </div>\
                    <div class=\"{pvstage}\">\
                      <div class=\"{pvrail}\">\
                        <div class=\"{pvcta}\" data-pv-cta=\"1\">+ Compose</div>\
                        <div data-pv-nav=\"1\">\
                          <div class=\"{pvitem} {pvon}\"><span>Inbox</span><b>4</b></div>\
                          <div class=\"{pvitem}\"><span>Starred</span><b>2</b></div>\
                          <div class=\"{pvitem}\"><span>Sent</span><b>18</b></div>\
                          <div class=\"{pvitem}\"><span>Archive</span><b>64</b></div>\
                        </div>\
                      </div>\
                      <div class=\"{pvlist}\" data-pv-list=\"1\">\
                        <div class=\"{pvrow}\"><b>2048-bit DKIM &amp; Custom MAIL FROM Active</b><span>Automated SPF, DMARC &amp; zero-tracking HTML body sanitization.</span></div>\
                        <div class=\"{pvrow}\"><b>Multi-Domain Catch-All &amp; Alias Rules</b><span>Run hello@, billing@, and support@ across unlimited tenant domains.</span></div>\
                        <div class=\"{pvrow}\"><b>Instant Search Indexed via ARM64 Vault</b><span>Sub-second search over attachments &amp; threads stored privately.</span></div>\
                      </div>\
                    </div>\
                  </div>\
                </div>\
              </section>\
              <div class=\"{marq_bar}\" role=\"region\" aria-label=\"Platform Security & Delivery Highlights\">\
                <button type=\"button\" class=\"{btn} {btnsm}\" data-marq-toggle=\"1\">Pause</button>\
                <div class=\"{marq_view}\">\
                  <div class=\"{marq_track}\" data-marq-track=\"1\" data-play=\"1\">\
                    <span>• Zero-JSON Binary Protocol</span><span>• ECDH P-256 + HKDF-SHA256</span><span>• Non-Extractable Device Keys</span><span>• Automated DKIM / SPF / DMARC</span><span>• Real-Time Bounce Suppression</span><span>• Public Calendar /book/&lt;slug&gt;</span><span>• 26-Tool Streamable MCP</span><span>• Native rsco-cli Binary</span>\
                    <span>• Zero-JSON Binary Protocol</span><span>• ECDH P-256 + HKDF-SHA256</span><span>• Non-Extractable Device Keys</span><span>• Automated DKIM / SPF / DMARC</span><span>• Real-Time Bounce Suppression</span><span>• Public Calendar /book/&lt;slug&gt;</span><span>• 26-Tool Streamable MCP</span><span>• Native rsco-cli Binary</span>\
                  </div>\
                </div>\
              </div>\
              <section id=\"features\" class=\"{reveal}\" style=\"display:grid;gap:1.5rem\">\
                <div class=\"{sechd}\">\
                  <span class=\"{pill}\">Concentric Unified Modules</span>\
                  <h2 class=\"{sech2}\">Everything a growing team needs, without clutter or seat fees.</h2>\
                  <p class=\"{cp}\">Clean modular surfaces unified by single-sign-on device attestation, URL state synchronization, and sub-second edge routing.</p>\
                </div>\
                <div class=\"{bento_outer}\">\
                  <div class=\"{bento}\">\
                    <article class=\"{bi} {bw}\">\
                      <span class=\"{bdg} {bdg_ok}\">mail.{d}</span>\
                      <h3 class=\"{ct}\">Multi-Tenant Business Email Suite</h3>\
                      <p class=\"{cp}\">High-density 3-pane inbox with thread conversation views, catch-all mailboxes, automated filter rules, privacy-first remote image blocking, and full-text S3 attachment search.</p>\
                      <div class=\"{binner}\">SPF · 2048-bit DKIM · bounce.&lt;domain&gt; · DMARC p=quarantine</div>\
                    </article>\
                    <article class=\"{bi} {bw}\">\
                      <span class=\"{bdg} {bdg_ok}\">admin.{d}</span>\
                      <h3 class=\"{ct}\">Zero-Brand Domains &amp; Instant Subdomains</h3>\
                      <p class=\"{cp}\">Claim an instant team subdomain in one click or connect custom domains with automated DNS record wizards, real-time DoH resolution checks, and automated bounce suppression.</p>\
                      <div class=\"{binner}\">rsco domain add company.com &amp;&amp; rsco domain verify company.com</div>\
                    </article>\
                    <article class=\"{bi}\">\
                      <span class=\"{bdg}\">cal.{d}</span>\
                      <h3 class=\"{ct}\">Calendar &amp; Public Booking Links</h3>\
                      <p class=\"{cp}\">Timezone-safe monthly schedule grid, recurring events, guest invites, and frictionless public appointment pages under /book/&lt;slug&gt;.</p>\
                    </article>\
                    <article class=\"{bi}\">\
                      <span class=\"{bdg}\">auth.{d}</span>\
                      <h3 class=\"{ct}\">Hardware-Bound Anti-Cloning Auth</h3>\
                      <p class=\"{cp}\">Copied session cookies fail signature attestation against IndexedDB ECDSA P-256 device keys and trigger instant global session revocation.</p>\
                    </article>\
                    <article class=\"{bi}\">\
                      <span class=\"{bdg}\">app.{d} &amp; mcp.{d}</span>\
                      <h3 class=\"{ct}\">Workplace, No-Code &amp; AI MCP</h3>\
                      <p class=\"{cp}\">Tasks with approval queues, engineering sprints, wiki spaces, custom data portals, native rsco CLI, and a 26-tool MCP server for agent memory.</p>\
                    </article>\
                  </div>\
                </div>\
              </section>\
              <section id=\"how-it-works\" class=\"{reveal}\" style=\"display:grid;gap:1.5rem\">\
                <div class=\"{sechd}\">\
                  <span class=\"{pill}\">3-Step Guided Onboarding</span>\
                  <h2 class=\"{sech2}\">From signup to authenticated business mail in under two minutes.</h2>\
                </div>\
                <div class=\"{steps}\">\
                  <article class=\"{scard}\"><span class=\"{bdg} {bdg_ok}\">Step 1</span><h3 class=\"{ct}\">Verify Identity &amp; Bind Device</h3><p class=\"{cp}\">Create a free workspace via OTP signup. Your browser or CLI generates a non-extractable ECDSA P-256 key automatically.</p></article>\
                  <article class=\"{scard}\"><span class=\"{bdg}\">Step 2</span><h3 class=\"{ct}\">Attach Domain or Subdomain</h3><p class=\"{cp}\">Claim a free subdomain or verify your own domain's TXT, MX, DKIM, SPF &amp; DMARC records with live verification.</p></article>\
                  <article class=\"{scard}\"><span class=\"{bdg}\">Step 3</span><h3 class=\"{ct}\">Create Mailboxes &amp; Automate</h3><p class=\"{cp}\">Provision unlimited team mailboxes, share calendar booking links, and automate workflows via rsco CLI or MCP.</p></article>\
                </div>\
              </section>\
              <section id=\"pricing\" class=\"{reveal}\" style=\"display:grid;gap:1.25rem\">\
                <div class=\"{sechd}\">\
                  <span class=\"{pill}\">Built For Startups</span>\
                  <h2 class=\"{sech2}\">Free workspace platform vs legacy per-inbox suites.</h2>\
                </div>\
                <div class=\"{tblw}\">\
                  <table class=\"{tbl}\">\
                    <thead><tr><th scope=\"col\">Capability</th><th scope=\"col\">RSCO Cloud (Startup Plan)</th><th scope=\"col\">Legacy Suites</th></tr></thead>\
                    <tbody>\
                      <tr><th scope=\"row\">Team Seats &amp; Custom Domains</th><td><strong>$0 / month · Unlimited</strong></td><td>$6 – $18 per user / month</td></tr>\
                      <tr><th scope=\"row\">API Security &amp; Wire Transport</th><td><strong>AES-256-GCM Binary + ECDSA Device Binding</strong></td><td>Plaintext JSON + Bearer Cookies</td></tr>\
                      <tr><th scope=\"row\">Calendar Booking Pages</th><td><strong>Included (/book/&lt;slug&gt;)</strong></td><td>Requires paid add-on tier</td></tr>\
                      <tr><th scope=\"row\">CLI &amp; AI Agent MCP Memory</th><td><strong>Native Binary + 26 MCP Tools Built-In</strong></td><td>External scripts or enterprise plans</td></tr>\
                    </tbody>\
                  </table>\
                </div>\
              </section>\
              <section id=\"faq\" class=\"{reveal}\" style=\"display:grid;gap:1.25rem\">\
                <div class=\"{sechd}\">\
                  <span class=\"{pill}\">Frequently Asked Questions</span>\
                  <h2 class=\"{sech2}\">Clear answers on pricing, security, and deliverability.</h2>\
                </div>\
                <div class=\"{faq}\">\
                  <details name=\"rsco-faq\" open><summary>Is RSCO Cloud free for startups with custom domains?</summary><p>Yes. Organization creation, custom domain onboarding, instant subdomains, team mailboxes, catch-all routing, calendar booking pages, workplace trackers, CLI, and MCP run at $0 per-seat platform cost.</p></details>\
                  <details name=\"rsco-faq\"><summary>Can anyone reuse my copied session cookies in another browser?</summary><p>No. Even if an attacker copies all cookies, storage entries, and spoofs your User-Agent, every portal requires a fresh ECDSA P-256 signature from your hardware-bound non-extractable key. Forged requests are rejected and immediately revoke the session family globally.</p></details>\
                  <details name=\"rsco-faq\"><summary>How does email deliverability work for custom domains?</summary><p>RSCO automatically provisions 2048-bit DKIM keys, custom bounce MAIL FROM alignment, aligned SPF records, DMARC enforcement, and real-time SNS bounce/complaint webhooks that auto-suppress invalid recipients.</p></details>\
                  <details name=\"rsco-faq\"><summary>Can AI agents and terminal scripts operate RSCO securely?</summary><p>Yes. Authenticate your terminal using <code>rsco auth login --web</code> or mint scoped Bearer tokens for <code>https://mcp.{d}/mcp</code> inside Developer &amp; Security.</p></details>\
                </div>\
              </section>\
            </main>\
            </div>\
            {footer_html}",
            lbg = cls("u_landing_bg"),
            m_main = cls("u_mmain"),
            hb = cls("u_hero_band"),
            hanim = cls("u_hero_anim"),
            pill = cls("u_pill"),
            h1 = cls("u_h1"),
            h1g = cls("u_h1_grad"),
            lead = cls("u_lead"),
            cta_row = cls("u_cta_row"),
            btn = cls("u_btn"),
            btnp = cls("u_btn_p"),
            btnlg = cls("u_btn_lg"),
            btnsm = cls("u_btn_sm"),
            metrics = cls("u_metrics"),
            mcell = cls("u_metric_cell"),
            frame = cls("u_frame"),
            pv = cls("u_pv"),
            pvbar = cls("u_pvbar"),
            pvdots = cls("u_pvdots"),
            pvtabs = cls("u_pv_tabs"),
            pvtab = cls("u_pv_tab"),
            pvstage = cls("u_pv_stage"),
            pvrail = cls("u_pvrail"),
            pvcta = cls("u_pvcta"),
            pvitem = cls("u_pvitem"),
            pvon = cls("u_pvon"),
            pvlist = cls("u_pvlist"),
            pvrow = cls("u_pvrow"),
            marq_bar = cls("u_marq_bar"),
            marq_view = cls("u_marq_view"),
            marq_track = cls("u_marq_track"),
            reveal = cls("u_reveal"),
            sechd = cls("u_sec_hd"),
            sech2 = cls("u_sec_h2"),
            cp = cls("u_cp"),
            bento_outer = cls("u_bento_outer"),
            bento = cls("u_bento"),
            bi = cls("u_bento_item"),
            bw = cls("u_bento_wide"),
            binner = cls("u_bento_inner"),
            bdg = cls("u_bdg"),
            bdg_ok = cls("u_bdg_ok"),
            ct = cls("u_ct"),
            steps = cls("u_steps"),
            scard = cls("u_step_card"),
            tblw = cls("u_tbl_wrap"),
            tbl = cls("u_tbl"),
            faq = cls("u_faq"),
        );

        return wrap_doc(
            SeoMeta {
                title: "RSCO Cloud — Free Business Email, Custom Domains, Calendar & Zero-Trust Workplace",
                desc: "Free startup suite for custom-domain business email, automated DKIM/SPF/DMARC DNS, calendar booking links, workplace sprints, native CLI, AI MCP memory, and anti-clone hardware security.",
                canonical: &format!("https://{d}/"),
                indexable: true,
                json_ld: Some(json_ld),
            },
            "landing",
            has_sid,
            sub,
            root_domain,
            &body,
            nonce,
            assets,
            bridge,
        );
    }

    let body = format!(
        "<div class=\"{app_shell}\">\
          <header class=\"{topbar}\"><div class=\"{brand}\"><span class=\"{mark}\">R</span><span>RSCO</span></div><span class=\"{sub_txt}\">Securing binary transport ({})...</span></header>\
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
    wrap_doc(
        SeoMeta {
            title: "RSCO Cloud Workspace",
            desc: "Encrypted business mail, calendar, domains, and workplace control plane.",
            canonical: "",
            indexable: false,
            json_ld: None,
        },
        "mail",
        has_sid,
        sub,
        root_domain,
        &body,
        nonce,
        assets,
        bridge,
    )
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
        "<main class=\"{aw}\"><section class=\"{ac}\"><h1 class=\"{ct}\">Schedule: {}</h1><p class=\"{cp}\">Loading open availability slots...</p></section></main>",
        html_escape(slug),
        aw = cls("u_auth_wrap"),
        ac = cls("u_auth_card"),
        ct = cls("u_ct"),
        cp = cls("u_cp"),
    );
    wrap_doc(
        SeoMeta {
            title: &format!("Schedule {slug} — RSCO Calendar"),
            desc: "Book a meeting slot on RSCO Calendar with instant email confirmation.",
            canonical: "",
            indexable: false,
            json_ld: None,
        },
        "booking",
        false,
        slug,
        root_domain,
        &body,
        nonce,
        assets,
        bridge,
    )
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
        return wrap_doc(
            SeoMeta { title: "Not Found", desc: "Site not found.", canonical: "", indexable: false, json_ld: None },
            "site",
            false,
            "sites",
            &root_domain,
            &format!("<main class=\"{}\"><section class=\"{}\"><h1>Site not found</h1></section></main>", cls("u_mmain"), cls("u_card")),
            nonce,
            assets,
            bridge,
        );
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
    wrap_doc(
        SeoMeta { title: site_title, desc: site_title, canonical: "", indexable: true, json_ld: None },
        "site",
        false,
        "sites",
        &root_domain,
        &content,
        nonce,
        assets,
        bridge,
    )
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
        return wrap_doc(
            SeoMeta { title: "Invalid Share", desc: "Invalid or expired share link.", canonical: "", indexable: false, json_ld: None },
            "share",
            false,
            "share",
            &root_domain,
            &format!("<main class=\"{}\"><section class=\"{}\"><h1>Share link invalid or expired</h1></section></main>", cls("u_mmain"), cls("u_card")),
            nonce,
            assets,
            bridge,
        );
    };

    let ws_id = grant.get_str("workspace_id").unwrap_or("");
    let rtype = grant.get_str("resource_type").unwrap_or("workspace");
    let rid = grant.get_str("resource_id").unwrap_or("");
    let access = grant.get_str("access_level").unwrap_or("read");

    let mut body_html = format!(
        "<main class=\"{}\"><section class=\"{}\"><div class=\"{} {}\"><h1 class=\"{}\">Shared {}</h1><span class=\"{}\">{} access</span></div>",
        cls("u_mmain"),
        cls("u_card"),
        cls("u_row"),
        cls("u_sp"),
        cls("u_ct"),
        html_escape(rtype),
        cls("u_bdg"),
        html_escape(access),
    );

    if (rtype == "sheet" || rtype == "collection") && !rid.is_empty() {
        if let Ok(Some(col)) = query_one(&db, "SELECT name, schema_json FROM nc_collections WHERE id = ?1 AND workspace_id = ?2 LIMIT 1", &[rid.into(), ws_id.into()]).await {
            let cname = col.get_str("name").unwrap_or("Sheet");
            body_html.push_str(&format!("<p class=\"{}\"><strong>{}</strong></p>", cls("u_cp"), html_escape(cname)));
            let schema_str = col.get_str("schema_json").unwrap_or("[]");
            let cols: Vec<String> = serde_json::from_str::<serde_json::Value>(schema_str)
                .ok()
                .and_then(|v| v.as_array().cloned())
                .map(|arr| arr.iter().filter_map(|f| f.get("name").and_then(|n| n.as_str()).map(String::from)).collect())
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec!["title".into(), "status".into(), "notes".into()]);
            let recs = query_rows(&db, "SELECT data_json FROM nc_records WHERE collection_id = ?1 AND workspace_id = ?2 ORDER BY created_at ASC LIMIT 200", &[rid.into(), ws_id.into()]).await.unwrap_or_default();
            body_html.push_str(&format!("<div class=\"{}\"><table class=\"{}\"><thead><tr><th>#</th>", cls("u_tbl_wrap"), cls("u_tbl")));
            for colname in &cols {
                body_html.push_str(&format!("<th>{}</th>", html_escape(colname)));
            }
            body_html.push_str("</tr></thead><tbody>");
            for (i, rec) in recs.iter().enumerate() {
                let obj = serde_json::from_str::<serde_json::Value>(rec.get_str("data_json").unwrap_or("{}")).unwrap_or(serde_json::json!({}));
                body_html.push_str(&format!("<tr><td>{}</td>", i + 1));
                for colname in &cols {
                    let cell = obj.get(colname).map(|v| match v { serde_json::Value::String(s) => s.clone(), _ => v.to_string() }).unwrap_or_default();
                    body_html.push_str(&format!("<td>{}</td>", html_escape(&cell)));
                }
                body_html.push_str("</tr>");
            }
            body_html.push_str("</tbody></table></div>");
        }
    } else if rtype == "wiki" || rtype == "doc" {
        let pages = if !rid.is_empty() && rid != ws_id {
            query_rows(&db, "SELECT title, body_md, version FROM wiki_pages WHERE id = ?1 AND workspace_id = ?2 LIMIT 1", &[rid.into(), ws_id.into()]).await.unwrap_or_default()
        } else {
            query_rows(&db, "SELECT title, body_md, version FROM wiki_pages WHERE workspace_id = ?1 LIMIT 50", &[ws_id.into()]).await.unwrap_or_default()
        };
        for pg in pages {
            body_html.push_str(&format!(
                "<article class=\"{}\"><div class=\"{} {}\"><strong>{}</strong><span class=\"{}\">v{}</span></div><pre class=\"{}\">{}</pre></article>",
                cls("u_thr_msg"),
                cls("u_row"),
                cls("u_sp"),
                html_escape(pg.get_str("title").unwrap_or("Document")),
                cls("u_bdg"),
                pg.get_i64("version").unwrap_or(1),
                cls("u_code_box"),
                html_escape(pg.get_str("body_md").unwrap_or("")),
            ));
        }
    } else if rtype == "tasks" {
        let items = query_rows(&db, "SELECT title, status, progress_pct FROM tasks WHERE workspace_id = ?1 LIMIT 100", &[ws_id.into()]).await.unwrap_or_default();
        body_html.push_str(&format!("<div class=\"{}\"><table class=\"{}\"><thead><tr><th>Task</th><th>Status</th><th>Progress</th></tr></thead><tbody>", cls("u_tbl_wrap"), cls("u_tbl")));
        for it in items {
            body_html.push_str(&format!(
                "<tr><td>{}</td><td><span class=\"{}\">{}</span></td><td>{}%</td></tr>",
                html_escape(it.get_str("title").unwrap_or("Task")),
                cls("u_bdg"),
                html_escape(it.get_str("status").unwrap_or("todo")),
                it.get_i64("progress_pct").unwrap_or(0),
            ));
        }
        body_html.push_str("</tbody></table></div>");
    } else {
        let items = query_rows(&db, "SELECT name, slug FROM workspaces WHERE id = ?1 LIMIT 1", &[ws_id.into()]).await.unwrap_or_default();
        for it in items {
            body_html.push_str(&format!("<p class=\"{}\">{}</p>", cls("u_cp"), html_escape(it.get_str("name").unwrap_or("Workspace"))));
        }
    }

    body_html.push_str("</section></main>");
    wrap_doc(
        SeoMeta { title: "Shared Workspace Item", desc: "Read-only shared view on RSCO Cloud.", canonical: "", indexable: false, json_ld: None },
        "share",
        false,
        "share",
        &root_domain,
        &body_html,
        nonce,
        assets,
        bridge,
    )
}
