//! `URL`, `URLSearchParams`, `atob` and `btoa` of `prelude.js`. What they give was compared with Node's.

mod common;

use common::{Bench, event};
use pawcord_plugin_api::Value;
use serde_json::json;

/// What the expression gives in a plugin. One that throws gives the error's name.
async fn run(expression: &str) -> Value {
    let script = format!(
        "export const onDispatch = () => {{
           try {{ return modify({{ data: {{ is: {expression} }} }}); }}
           catch (error) {{ return modify({{ data: {{ is: error.name }} }}); }}
         }};"
    );
    let bench = Bench::one("[interests]\nevents = ['E']", &script).await;
    let mut event = event("E", Value::Null);
    bench.plugins[0].on_dispatch(&mut event);
    event.data["is"].take()
}

async fn check(cases: &[(&str, Value)]) {
    for (expression, is) in cases {
        assert_eq!(run(expression).await, *is, "{expression}");
    }
}

#[tokio::test]
async fn urls_are_read() {
    check(&[
        (
            "(({ href, origin, protocol, username, password, host, hostname, port, pathname, search, hash }) =>
               [href, origin, protocol, username, password, host, hostname, port, pathname, search, hash])
               (new URL(' HTTPS://us:p%40@EXAMPLE.com:8443/a/./b/../ü?q=a b#x y '))",
            json!([
                "https://us:p%40@example.com:8443/a/%C3%BC?q=a%20b#x%20y", "https://example.com:8443", "https:",
                "us", "p%40", "example.com:8443", "example.com", "8443", "/a/%C3%BC", "?q=a%20b", "#x%20y",
            ]),
        ),
        ("new URL('https://a:443\\\\b')", json!("https://a/b")),
        ("new URL('../x?y', 'https://a/b/c/d?z#w').href", json!("https://a/b/x?y")),
        ("new URL('//b/c', 'https://a/x').href", json!("https://b/c")),
        ("new URL('#n', 'mailto:me').href", json!("mailto:me#n")),
        ("new URL('http://0x7f.1/').hostname", json!("127.0.0.1")),
        ("new URL('http://[1:0:0:2:0:0:0:3]/').hostname", json!("[1:0:0:2::3]")),
        ("new URL('https://münchen.de/').hostname", json!("xn--mnchen-3ya.de")),
        ("new URL('discord://-/channels/1').pathname", json!("/channels/1")),
        ("[URL.canParse('x'), URL.canParse('x', 'https://a'), URL.parse('x')]", json!([false, true, null])),
    ])
    .await;
    for wrong in [
        "x",
        "https://",
        "http://a b",
        "http://a:99999",
        "http://256.1.1.1",
        "http://[::1",
    ] {
        assert_eq!(
            run(&format!("new URL({wrong:?}).href")).await,
            "TypeError",
            "{wrong}"
        );
    }
}

#[tokio::test]
async fn urls_can_be_changed() {
    check(&[
        (
            "(() => { const u = new URL('https://a/b?c=1'); u.host = 'x:9'; u.pathname = 'y z'; u.hash = 'h';
               u.searchParams.append('d', 'e&f'); u.protocol = 'foo'; u.port = 'no'; return u; })()",
            json!("https://x:9/y%20z?c=1&d=e%26f#h"),
        ),
        (
            "(() => { const u = new URL('https://a/?b=1'), p = u.searchParams; u.search = '?c=2';
               const seen = [...p]; p.delete('c'); return [seen, u.href]; })()",
            json!([[["c", "2"]], "https://a/"]),
        ),
    ])
    .await;
}

#[tokio::test]
async fn search_params() {
    check(&[
        ("[...new URLSearchParams('?a=1&b=%F0%9F%98%80&c=%ff&d=x+y%2B&&e')]",
            json!([["a", "1"], ["b", "😀"], ["c", "\u{fffd}"], ["d", "x y+"], ["e", ""]])),
        ("String(new URLSearchParams({ a: 1, b: \"~!'()* ü\" }))",
            json!("a=1&b=%7E%21%27%28%29*+%C3%BC")),
        (
            "(() => { const p = new URLSearchParams([['b', 1], ['a', 2], ['b', 3]]); p.set('b', 9); p.sort();
               return [String(p), p.size, p.get('x'), p.getAll('b'), p.has('a', '2'), p.has('a', '3')]; })()",
            json!(["a=2&b=9", 2, null, ["9"], true, false]),
        ),
        ("new URLSearchParams([['a']])", json!("TypeError")),
    ])
    .await;
}

#[tokio::test]
async fn base64() {
    check(&[
        (
            "[btoa(''), btoa('a'), btoa('ab'), btoa('\\xff\\0é')]",
            json!(["", "YQ==", "YWI=", "/wDp"]),
        ),
        (
            "[atob(' Y Q = = '), atob('YWI'), atob('/wDp')]",
            json!(["a", "ab", "\u{ff}\0é"]),
        ),
        ("btoa('€')", json!("InvalidCharacterError")),
        ("atob('a')", json!("InvalidCharacterError")),
        ("atob('YQ=')", json!("InvalidCharacterError")),
        // A quarter of a second is the limit elsewhere; this has 25 ms.
        ("atob(btoa('x'.repeat(3000))).length", json!(3000)),
    ])
    .await;
}

#[tokio::test]
async fn large_ones_fit_into_the_memory() {
    let bench = Bench::one(
        "",
        "const text = 'x'.repeat(60_000);
         if (atob(btoa(text)) !== text) throw new Error('changed');
         const many = new URLSearchParams('a=1&'.repeat(3_000));
         if (many.size !== 3_000) throw new Error('lost');",
    )
    .await;
    assert_eq!(bench.status("t"), pawcord_scripting::Status::Running);
}
