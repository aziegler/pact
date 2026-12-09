//! The page a phone's browser opens in place of a site whose group's limit
//! is used up. It needs no sign-in: it only repeats what the address says,
//! and links to "More time…" on the dashboard.

use axum::extract::Query;
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::response::IntoResponse;
use serde::Deserialize;

const MAX_TEXT: usize = 200;

#[derive(Deserialize)]
pub struct LimitQuery {
    group: Option<String>,
    site: Option<String>,
    user: Option<i64>,
}

pub async fn page(Query(query): Query<LimitQuery>) -> impl IntoResponse {
    let text = |value: Option<String>| -> String {
        escape(
            &value
                .unwrap_or_default()
                .chars()
                .take(MAX_TEXT)
                .collect::<String>(),
        )
    };
    let group_raw = query.group.clone().unwrap_or_default();
    let group = text(query.group);
    let site = text(query.site);
    let what = if site.is_empty() {
        "This site".to_owned()
    } else {
        format!("<b>{site}</b>")
    };
    let limit = if group.is_empty() {
        "today's limit is used up".to_owned()
    } else {
        format!("today's limit for <b>{group}</b> is used up")
    };
    let more = match query.user {
        Some(user) if !group_raw.is_empty() => format!(
            r#"<p><a class="button" href="/?user={user}&amp;more={}">More time…</a></p>"#,
            escape(&encode(&group_raw))
        ),
        _ => String::new(),
    };
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Limit reached · Pact</title>
<style>
body {{ font-family: system-ui, sans-serif; margin: 0; padding: 2rem 1.25rem; color: #1f2328; background: #f6f7f9; }}
main {{ max-width: 28rem; margin: 3rem auto; background: #fff; border-radius: 12px; padding: 1.5rem; box-shadow: 0 1px 3px rgba(0,0,0,.08); }}
h1 {{ font-size: 1.3rem; margin: 0 0 .75rem; }}
p {{ line-height: 1.5; margin: .5rem 0; }}
.muted {{ color: #59636e; }}
.button {{ display: inline-block; margin-top: .5rem; padding: .6rem 1rem; border-radius: 8px; background: #2f6feb; color: #fff; text-decoration: none; }}
@media (prefers-color-scheme: dark) {{
  body {{ background: #0d1117; color: #e6edf3; }}
  main {{ background: #161b22; box-shadow: none; }}
  .muted {{ color: #9198a1; }}
}}
</style>
</head>
<body>
<main>
<h1>Limit reached</h1>
<p>{what} is closed: {limit}.</p>
<p class="muted">Other sites still work: open a new tab, or type another address.</p>
{more}
</main>
</body>
</html>
"#
    );
    (
        [
            (CONTENT_TYPE, "text/html; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
            (
                CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; form-action 'none'; frame-ancestors 'none'",
            ),
        ],
        html,
    )
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_the_address_is_escaped() {
        assert_eq!(
            escape(r#"<script>"a"&'b'"#),
            "&lt;script&gt;&quot;a&quot;&amp;&#39;b&#39;"
        );
        assert_eq!(encode("Other programs"), "Other%20programs");
    }
}
