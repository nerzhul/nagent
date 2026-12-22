//! Smoke tests for the embedded static frontend assets.
//!
//! The chat UI pulls in a few vendored JavaScript libraries (`marked`,
//! DOMPurify) eagerly for markdown rendering, plus two heavier vendors
//! (KaTeX, highlight.js) that `vendor-lazy.js` loads on demand. These
//! tests guard the compile-time `rust-embed` wiring so a future
//! refactor that drops one of the files (or breaks the `<script>` tags
//! in `index.html` / the lazy-loader wiring) surfaces as a CI failure
//! rather than a silent UI regression.
//!
//! The tests do not exercise any JavaScript — they only confirm that
//! the right bytes are reachable at the right paths with the right
//! MIME types.

use nagent_server::http::build_router;
use nagent_server::testing::app_state;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// Spin up an axum router on an ephemeral port. Uses the
/// phase-5.B test builder so the only thing the test file owns
/// is the bind + listen boilerplate (mirrored in
/// `multiuser_isolation.rs`; kept inline so each `tests/*.rs`
/// stays self-contained — each is a separate compilation unit).
async fn serve_once() -> String {
    let state = app_state().build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    // Hold the shutdown sender alive until the test ends so the server
    // does not exit between the test body and any later assertions.
    std::mem::forget(tx);
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_relabels_system_prompt_to_additional_instructions() {
    // The admin-configured `LLM_SYSTEM_PROMPT` is the new canonical
    // system message; the textarea in `index.html` is an *extension*
    // the user can append. Renaming the label is a load-bearing
    // documentation change — the previous "System prompt" wording
    // would mislead users into thinking their input replaces the
    // server default. Substring guard against the rename being
    // reverted or skipped in a future refactor.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("Additional instructions"),
        "index.html no longer carries the `Additional instructions` label \
         for the #chat-system textarea. Users would mistake the field \
         for a full system-prompt replacement instead of an extension \
         appended after the server default."
    );
    assert!(
        html.contains("placeholder=\"Optional. Appended to the server's default system prompt.\""),
        "index.html #chat-system placeholder no longer mentions the server default. \
         Without it, users have no in-UI signal that the server prepends its own prompt."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn markdown_vendor_loading_contract() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // The chat UI parses assistant replies through `marked` and
    // sanitizes the HTML through `DOMPurify`. If either `<script>` tag
    // is missing, the chat will fall back to rendering raw markdown
    // source (`**bold**`, etc.) to the user.
    assert!(
        html.contains("/static/vendor/marked/marked.min.js"),
        "index.html does not include the marked vendor script tag"
    );
    assert!(
        html.contains("/static/vendor/sanitize/purify.min.js"),
        "index.html does not include the DOMPurify vendor script tag"
    );
    // KaTeX + highlight.js are lazy-loaded through `vendor-lazy.js`
    // (P2-5): the render paths degrade gracefully without them (raw
    // code / raw math), and each ~600 KB vendor pair is only fetched
    // when rendered content actually contains code / math. An eager
    // `<script>` / `<link>` tag in index.html would regress the
    // contract — every page load would pay the full download.
    let lazy_assets = [
        "/static/vendor/katex/katex.min.css",
        "/static/vendor/katex/katex.min.js",
        "/static/vendor/katex/contrib/auto-render.min.js",
        "/static/vendor/highlight/github-dark.min.css",
        "/static/vendor/highlight/highlight.min.js",
    ];
    for eager in &lazy_assets {
        assert!(
            !html.contains(eager),
            "index.html eagerly references {eager} — KaTeX and \
             highlight.js must stay lazy-loaded through \
             /static/vendor-lazy.js"
        );
    }
    // The lazy loader must stay wired to all five vendor assets: a
    // dropped path silently degrades math / code rendering to raw
    // text with no eager-load fallback left.
    let lazy = reqwest::get(format!("{base}/static/vendor-lazy.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for asset in &lazy_assets {
        assert!(
            lazy.contains(asset),
            "vendor-lazy.js does not reference {asset} — the lazy \
             loader is broken for this asset"
        );
    }
    // The three render-path modules must import the loader; without
    // the import nothing ever triggers the lazy fetch.
    for module in [
        "/static/chat/render.js",
        "/static/vue-components.js",
        "/static/skills.js",
    ] {
        let src = reqwest::get(format!("{base}{module}"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            src.contains("/static/vendor-lazy.js"),
            "{module} no longer imports /static/vendor-lazy.js — the \
             lazy vendor fetch would never be triggered from this \
             render path"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_static_asset_returns_404() {
    // Firefox (and the browser preload scanner) probes for
    // `<asset>.map` next to every minified vendor script —
    // `ort.min.js.map`, `purify.min.js.map`, `marked.min.js.map`,
    // the KaTeX bundle. We deliberately do NOT ship those `.map`
    // files in the binary (devtools UX in production is not worth
    // the extra megabytes), so the server MUST answer with a real
    // 404, not "200 OK" + an empty body.
    //
    // The previous behaviour returned 200 + zero bytes for any
    // path the embedded `StaticAssets` did not contain. Firefox
    // treats that as "the source map exists and is broken" and
    // emits `JSON.parse: unexpected end of data at line 1 column 1`
    // every time the user opens DevTools — exactly the console
    // noise reported against `ort.min.js.map` and
    // `purify.min.js.map`.
    let base = serve_once().await;

    for path in [
        "/static/vendor/ort/ort.min.js.map",
        "/static/vendor/sanitize/purify.min.js.map",
        "/static/vendor/marked/marked.min.js.map",
        "/static/vendor/katex/katex.min.js.map",
        // A path that is also "missing" but exercises a
        // non-vendor lookup and the empty subdirectory case, just
        // to confirm the lookup is done by full key.
        "/static/does-not-exist.js",
    ] {
        let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::NOT_FOUND,
            "{path} returned {} instead of 404; a 200-with-empty-body response \
             would surface in Firefox as `JSON.parse: unexpected end of data` \
             every time the user opens DevTools.",
            resp.status(),
        );
        // The body must NOT carry a JS / source-map / JSON MIME
        // type — that combination is exactly what Firefox tries to
        // JSON.parse. We assert against the offending types so a
        // future refactor that changes the 404 MIME trips this
        // guard.
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            !ctype.starts_with("application/javascript")
                && !ctype.starts_with("application/json")
                && !ctype.starts_with("application/octet-stream"),
            "{path} returned Content-Type `{ctype}` for a missing asset. \
             Firefox / Chrome would attempt to parse this as a source map and \
             surface `JSON.parse: unexpected end of data` to the user.",
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn existing_static_assets_still_return_200() {
    // Regression guard for the previous fix: turning the
    // missing-asset path into a 404 must not flip existing
    // assets to 404 too. We probe a known-present vendor file
    // and assert its body starts with the right banner.
    let base = serve_once().await;
    for (path, banner) in [
        ("/static/vendor/ort/ort.min.js", "ort"),
        ("/static/vendor/sanitize/purify.min.js", "DOMPurify"),
        ("/static/vendor/highlight/highlight.min.js", "Highlight.js"),
        (
            "/static/vendor/highlight/github-dark.min.css",
            "GitHub Dark",
        ),
    ] {
        let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "{path} regressed: existing vendor asset no longer served with 200 after the missing-asset 404 fix"
        );
        let body = resp.text().await.unwrap();
        assert!(
            body.contains(banner),
            "{path} body did not contain expected banner `{banner}` — was the asset replaced?"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_module_cores_are_served_with_js_mime() {
    // chat.js is an ES module that statically imports these core
    // modules (chat-fork-core.js since the C5 fork-pairing fix,
    // settings-io-core.js since C7). A 404 on any of them would
    // make the WHOLE chat module fail to load (the browser refuses
    // the import graph), so guard the 200 + JS MIME explicitly.
    let base = serve_once().await;
    for path in [
        "/static/chat-fork-core.js",
        "/static/settings-io-core.js",
        "/static/chat-sessions.js",
        "/static/chat-export.js",
        // 6c-2 module split: the messages view + the chat/ clusters are
        // statically imported by chat.js, so a 404 on any of them breaks
        // the whole chat module graph.
        "/static/chat-messages-view.js",
        "/static/chat/messages.js",
        "/static/chat/render.js",
        "/static/chat/stream.js",
        "/static/chat/tools.js",
        "/static/chat/tool-cards.js",
        "/static/chat/sessions.js",
        "/static/chat/location.js",
    ] {
        let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "{path} did not return 200 — chat.js statically imports it, so the \
             entire chat module would fail to load in the browser"
        );
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ctype.starts_with("application/javascript") || ctype.starts_with("text/javascript"),
            "{path} returned Content-Type `{ctype}`; browsers refuse to execute \
             an ES module import unless the MIME is a JavaScript type"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn markdown_vendors_are_served_with_js_mime() {
    let base = serve_once().await;

    for (path, expect_banner) in [
        (
            "/static/vendor/marked/marked.min.js",
            "marked v", // banner starts with "marked v15.0.7 - a markdown parser"
        ),
        (
            "/static/vendor/sanitize/purify.min.js",
            "DOMPurify", // banner: "DOMPurify 3.2.4"
        ),
        (
            "/static/vendor/katex/katex.min.js",
            "katex", // banner: "@licstart KaTeX" / "katex.min.js"
        ),
        (
            "/static/vendor/katex/contrib/auto-render.min.js",
            "renderMathInElement",
        ),
    ] {
        let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "{path} did not return 200"
        );
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ctype.starts_with("application/javascript"),
            "{path} had unexpected Content-Type `{ctype}` (expected `application/javascript…`)"
        );
        let body = resp.text().await.unwrap();
        assert!(
            body.contains(expect_banner),
            "{path} body did not contain the expected banner `{expect_banner}` — was the file replaced?"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn katex_stylesheet_and_fonts_are_served() {
    let base = serve_once().await;

    // The CSS file must arrive with a `text/css` content type or the
    // browser will refuse to apply it; the body must include the
    // `.katex` class so we know the file actually contains KaTeX's
    // styles and not an HTML 404 page.
    let css = reqwest::get(format!("{base}/static/vendor/katex/katex.min.css"))
        .await
        .unwrap();
    assert_eq!(css.status(), reqwest::StatusCode::OK);
    let css_ctype = css
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        css_ctype.starts_with("text/css"),
        "katex.min.css Content-Type was `{css_ctype}`"
    );
    let css_body = css.text().await.unwrap();
    assert!(
        css_body.contains(".katex"),
        "katex.min.css does not look like a KaTeX stylesheet"
    );

    // At least one font file must be served with the correct
    // `font/woff2` MIME type. Browsers refuse to load fonts with the
    // wrong Content-Type, so a missing `font/woff2` mapping in
    // `mime_for` would silently break all math glyphs.
    let font_path = "/static/vendor/katex/fonts/KaTeX_Main-Regular.woff2";
    let font = reqwest::get(format!("{base}{font_path}")).await.unwrap();
    assert_eq!(font.status(), reqwest::StatusCode::OK);
    let font_ctype = font
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        font_ctype.starts_with("font/woff2"),
        "{font_path} Content-Type was `{font_ctype}` (expected `font/woff2`)"
    );
    // The body should start with the WOFF2 magic bytes (`wOF2` in
    // ASCII). If this fails, the binary was corrupted in transit or
    // served from the wrong path.
    let bytes = font.bytes().await.unwrap();
    assert!(
        bytes.len() >= 4 && &bytes[..4] == b"wOF2",
        "{font_path} did not start with the WOFF2 magic — got {} bytes",
        bytes.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_carries_math_bracket_normalizer() {
    // Since the 6c-0/6c-2 module split the chat markdown pipeline lives
    // in vue-components.js (`normalizeMathDelimiters` + `markdownToHtml`,
    // consumed by the `Markdown` component and by chat/render.js's
    // `applyMarkdown`) — the guards below search that module plus the
    // chat render cluster.
    let base = serve_once().await;
    let components = reqwest::get(format!("{base}/static/vue-components.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let render = reqwest::get(format!("{base}/static/chat/render.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let body = format!("{components}\n{render}");

    // The chat markdown pipeline must define `normalizeMathDelimiters`.
    // Without it, an LLM that wraps math in `[ ... ]` (its own
    // LaTeX-flavoured bracket pair) leaves the source verbatim on screen
    // because marked has no math support and KaTeX has no delimiters.
    assert!(
        body.contains("function normalizeMathDelimiters"),
        "vue-components.js no longer defines normalizeMathDelimiters — bracket-wrapped math will render as raw LaTeX source again"
    );

    // Both regex passes must guard against eating the inner of a real
    // markdown link (`(?!\s*\()`) and against re-processing the
    // already-converted `\[...\]` blocks (the `(?<!\\)` lookbehind on
    // the single-line pass). Without the lookbehind, the second pass
    // double-applies and the output ends up with stray `\\` prefixes.
    assert!(
        body.contains("(?<!\\\\)\\[(\\s*\\\\[a-zA-Z]"),
        "vue-components.js is missing the negative lookbehind on the single-line math regex — already-converted blocks will be re-processed and produce stray backslashes"
    );
    assert!(
        body.matches(r"(?!\s*\()").count() >= 2,
        r"vue-components.js no longer carries the (?!\s*\() link-protection lookahead on both math regex passes"
    );

    // The chat render path must actually run the pipeline: chat/render.js
    // feeds every markdown render through `markdownToHtml`.
    assert!(
        render.contains("markdownToHtml("),
        "chat/render.js no longer routes markdown rendering through `markdownToHtml` — the DOMPurify + math-delimiter pipeline is bypassed."
    );

    // Guard against the duplicate-declaration footgun: a sloppy edit of
    // the markdown layer once left two pipeline declarations in one
    // file, which the browser surfaces as `Uncaught SyntaxError:
    // redeclaration` and kills the chat on first reply.
    let render_md_count = body.matches("function markdownToHtml(").count();
    assert_eq!(
        render_md_count, 1,
        "chat markdown pipeline declares `function markdownToHtml` {render_md_count} times (expected 1). Duplicate declarations make the chat fail with `Uncaught SyntaxError: redeclaration of function markdownToHtml` on first reply."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_js_routes_shared_vad_through_active_recorder() {
    // Both Transcript and Discussion modes create their own
    // `AudioCapture` (each with its own WebSocket) but share a single
    // MicVAD — there is only one microphone stream. MicVAD accepts
    // its `onFrameProcessed` / `onSpeechEnd` callbacks *once at
    // construction time* and offers no API to swap them later, so the
    // shared closures must dispatch through a mutable "active
    // recorder" pointer that the currently-recording instance sets in
    // `_onButtonClick` and clears in `_stop`. Without this dispatch,
    // the first instance to call `ensureVad()` permanently owns the
    // VAD events — audio frames would keep being sent through that
    // instance's (eventually closed) WebSocket, and the second
    // instance would silently stop receiving FinalTranscripts after a
    // single mode switch.
    //
    // This is a substring-level guard: it does not exercise the JS,
    // it only fails if the dispatch mechanism disappears from the
    // served file (e.g. a refactor reintroduces per-instance closures
    // that capture `this`).
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/audio.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        body.contains("let activeRecorder = null"),
        "audio.js is missing the module-level `activeRecorder` pointer. Without it, the first AudioCapture to initialize the VAD permanently owns the shared MicVAD callbacks and the second mode silently loses voice input."
    );

    // The shared VAD's frame and speech-end callbacks must route
    // through `activeRecorder`, not capture `this` of whichever
    // instance initialized the VAD first. We check for the dispatch
    // shim inside both callbacks.
    assert!(
        body.contains("const rec = activeRecorder;")
            && body.contains("rec.pendingAudioTs.push(performance.now());")
            && body.contains("rec._sendFrame(encodeAudioFrame(audioFloat32));"),
        "audio.js VAD closures do not dispatch through `activeRecorder`. Audio frames will be sent to the wrong instance's WebSocket on mode switches."
    );

    // The pointer must be set *before* `sharedVad.start()` so the
    // first post-resume frame already routes to the new instance's
    // WebSocket, and cleared in `_stop()` so stale frames between
    // `sharedVad.pause()` and the WS close get dropped.
    assert!(
        body.contains("activeRecorder = this;")
            && body.contains("if (activeRecorder === this) activeRecorder = null;"),
        "audio.js does not set/clear `activeRecorder` on the recorder lifecycle. Either the wiring is missing or it has been moved to the wrong hook."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_js_yields_other_recorders_on_record_click() {
    // Pressing Record in one mode must stop the other mode's
    // `AudioCapture` and discard the audio it was capturing at that
    // instant — otherwise the user gets a stray FinalTranscript in
    // the wrong mode whenever they cross-talk between Transcript
    // and Discussion. Implementation contract:
    //
    //   - Every `AudioCapture` registers itself in a module-level
    //     set so the Record-click handler can find its siblings.
    //   - Each click captures a generation counter, then iterates
    //     that set and `_stop()`s every other instance.
    //   - Each `_stop()` bumps the generation, and the in-flight
    //     `_onButtonClick` checks it after every `await` to avoid
    //     racing through `_connect()` after a takeover.
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/audio.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        body.contains("const allRecorders = new Set()"),
        "audio.js is missing the module-level `allRecorders` registry. Without it, clicking Record in one mode has no way to find and stop the AudioCapture instance owned by the other mode."
    );

    // The constructor must register `this`. We check for the call site
    // rather than the constructor line because the source has shifted
    // around across refactors and a brittle anchor would fail
    // unnecessarily.
    assert!(
        body.contains("allRecorders.add(this)"),
        "audio.js no longer registers each AudioCapture in `allRecorders` from its constructor. Cross-instance takeover is impossible."
    );

    // The Record-click handler must iterate the registry and `_stop()`
    // every peer before starting its own session.
    assert!(
        body.contains("for (const other of allRecorders)")
            && body.contains("if (other !== this) other._stop()"),
        "audio.js Record-click handler no longer tears down peer AudioCapture instances. Pressing Record in one mode leaves the other mode's session running, and audio captured at that instant still ends up in its transcript/chat."
    );

    // Generation counter: each click must capture its own generation,
    // and each `_stop()` must bump it, so an in-flight setup bails out
    // after a takeover instead of clobbering `activeRecorder`.
    assert!(
        body.contains("this._clickGeneration = 0")
            && body.contains("++this._clickGeneration")
            && body.contains("myGen !== this._clickGeneration"),
        "audio.js is missing the click-generation guard. After a takeover, the losing click can race past `await this._connect()` and overwrite `activeRecorder`, breaking the new owner."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_aborts_inflight_reply_on_mode_toggle() {
    // Switching modes is symmetric in the visual layer (`.view[hidden]
    // { display: none }` hides the inactive view), but the in-flight
    // LLM reply in Discussion is owned by `chat.js` and has no DOM
    // hook — it needs an explicit `modechange` listener that aborts
    // the controller and resets the turn queue. Without it, tokens
    // keep streaming into a hidden view and any queued turns (typed
    // or transcribed) wake up against a session the user just left.
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/chat.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        body.contains(r#"document.addEventListener("modechange""#),
        "chat.js does not listen for `modechange`. Switching to the Transcript tab while a chat reply is streaming leaves tokens flowing into the hidden Discussion view."
    );

    // The listener must (a) only act on the way *out* of Discussion
    // (otherwise switching back would abort nothing-and-everything),
    // and (b) actually abort the controller + drop the queue — same
    // teardown shape as `switchToSession` / `newSession`.
    assert!(
        body.contains("e?.detail?.mode === \"discussion\"")
            && body.contains("inf.controller.abort()")
            && body.contains("resetTurnQueue()"),
        "chat.js modechange handler does not call both an abort on the in-flight controller and `resetTurnQueue()`, or it does not guard against firing when switching back to Discussion. Without both calls the in-flight reply or the queued turns survive a mode switch."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_parses_tool_call_and_tool_result_sse_events() {
    // The LLM proxy emits named SSE events (`event: tool_call`,
    // `event: tool_result`, `event: error`) alongside the OpenAI
    // `data:` chunks. chat.js must route each event to the matching
    // handler — without this, tool bubbles never render and the
    // assistant bubble stays on its initial loader spinner.
    //
    // This is a substring-level guard against the SSE-routing code
    // disappearing from a refactor. Since the 6c-2 split the SSE loop
    // lives in chat/stream.js.
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/chat/stream.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        body.contains("currentEventName === \"tool_call\""),
        "chat/stream.js no longer routes `event: tool_call` to the tool-bubble renderer. Tool calls from the LLM proxy will never render."
    );
    assert!(
        body.contains("currentEventName === \"tool_result\""),
        "chat/stream.js no longer routes `event: tool_result` to resolveToolBubble. Tool results stay invisible and the spinner never clears."
    );
    assert!(
        body.contains("appendToolBubble(") && body.contains("resolveToolBubble("),
        "chat/stream.js is missing the appendToolBubble/resolveToolBubble dispatch — the tool-bubble DOM contract is broken."
    );
    // The named-event paths must call JSON.parse on a *trimmed*
    // payload. The server emits single-line `data:` so any
    // implementation that accumulates with a trailing `\n` will
    // throw on `JSON.parse` and silently drop the event. The
    // existence of `dataPayload.trim()` next to the named-event
    // branches is what we guard here.
    assert!(
        body.contains("JSON.parse(dataPayload.trim())"),
        "chat/stream.js does not trim `dataPayload` before JSON.parse on the named-event branches (tool_call / tool_result / error). Trailing whitespace from multi-line accumulation would throw JSON.parse and silently drop the event — exactly the bug that left tool bubbles stuck on the spinner."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_restores_tool_entries_after_reload() {
    // `chat_messages` persists only the final assistant text — tool calls
    // and their results live in the browser's local history and in
    // `chat_tool_events`. A reload that rebuilt the list purely from the
    // server response therefore dropped every tool entry, so the user saw
    // no tool output at all after CTRL+F5. The merge in chat/server-sync.js
    // must keep the local rows that carry `tool_calls` and re-attach the
    // persisted events onto `tool_results`, which is what
    // chat-messages-view.js `toolEntries` reads.
    let base = serve_once().await;
    let sync = reqwest::get(format!("{base}/static/chat/server-sync.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        sync.contains("Array.isArray(m.tool_calls) && m.tool_calls.length > 0"),
        "chat/server-sync.js no longer keeps local history rows that carry `tool_calls`. `chat_messages` never stores them, so dropping them here erases every tool entry on reload."
    );
    assert!(
        sync.contains("mergeServerToolEvents"),
        "chat/server-sync.js no longer merges `GET /v1/chat/session/{{sid}}/tool-events` into the reloaded history. Tool results disappear from the restored conversation."
    );
    assert!(
        sync.contains("target.tool_results[ev.tool_call_id] ="),
        "chat/server-sync.js no longer writes persisted tool events into `tool_results`. `toolEntries` in chat-messages-view.js reads that map, so the entries render empty."
    );
    assert!(
        sync.contains("function anchorForToolRow("),
        "chat/server-sync.js no longer anchors a tool-bearing local row on the assistant message that follows its user prompt. Falling back to a plain timestamp sort puts the tool block above the user message it answered."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_render_history_avoids_duplicate_tool_bubble_after_refresh() {
    // Regression guard for the "tool running…" pill that used to stick
    // around on past assistant turns after a page refresh. The
    // rehydration loop in `renderHistory` walks an assistant message's
    // `tool_calls[]` (creating one running `<details>` per id) and
    // then the matching `role: "tool"` entry. Calling
    // `appendToolBubble` again on the `role: "tool"` path produces a
    // second `<details>` with the same `data-tool-id`; the subsequent
    // `resolveToolBubble` only flips the FIRST match to `ok`, leaving
    // the duplicate stuck in `--running`.
    //
    // The fix gates the second `appendToolBubble` call on a
    // `querySelector` for an existing matching `<details>`. We assert
    // the source still carries the guard so a future refactor that
    // re-merges the two branches trips this test. Since the 6c-2 split
    // the rehydration pass is `syncMessagesDom` in chat/render.js and
    // `resolveToolBubble` lives in chat/tools.js.
    let base = serve_once().await;
    let render = reqwest::get(format!("{base}/static/chat/render.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let tools = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let body = format!("{render}\n{tools}");
    assert!(
        body.contains("data-tool-id=\"${CSS.escape(id)}\""),
        "chat/render.js `syncMessagesDom` lost the existing-`<details>` lookup used to deduplicate tool bubbles on refresh. Without it each tool call renders twice and one of them stays stuck on the 'running…' indicator."
    );
    // The persisted `role: \"tool\"` entry must carry the
    // server-curated `summary` so the rehydrated pill text matches
    // the live stream byte-for-byte (≤ 80 chars on success vs.
    // ≤ 117 chars + \"…\" recomputed from `content`).
    assert!(
        body.contains("summary: summary || \"\""),
        "chat/tools.js `resolveToolBubble` no longer persists the server-curated `summary` on the `role: \"tool\"` history entry. A page refresh now shows a longer (and visually divergent) tool pill than the user saw live."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn css_hides_inactive_view_with_higher_specificity() {
    // Both mode views are `<main>` elements. The Transcript tab sets
    // `hidden` on `#view-discussion` (and vice versa) to swap the
    // active panel. CSS specificity is the catch: `#view-discussion
    // { display: flex; ... }` has specificity (1, 0, 0), so a plain
    // `.view[hidden] { display: none; }` rule at (0, 2, 0) loses and
    // the Discussion panel keeps showing — the user clicks Transcript
    // and nothing visibly changes (besides the in-flight abort path).
    //
    // The fix raises the hide rule's specificity by including the ID,
    // so `(1, 1, 0)` beats the flex override. This test guards the
    // served CSS for both halves of that contract: the selector list
    // mentions both view IDs, and it really is `display: none`.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // The hide rule must mention both view IDs together with the
    // `[hidden]` attribute and `display: none`. We don't pin the
    // exact line layout (single-line vs multi-line) — a brittle
    // anchor would just force a future formatter refactor to fight
    // this test.
    assert!(
        css.contains("#view-welcome[hidden]")
            && css.contains("#view-transcript[hidden]")
            && css.contains("#view-discussion[hidden]")
            && css.contains("#view-stories[hidden]")
            && css.contains("#view-prs[hidden]")
            && css.contains("display: none"),
        "style.css no longer carries the high-specificity `[hidden] {{ display: none }}` rule for every view ID. Without the new view's ID in the selector list, the global `main {{ display: block }}` rule beats the user-agent `[hidden]` rule and the inactive view stays visible on top of every other panel."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_renders_weather_widget_for_get_weather() {
    // `get_weather` returns a structured JSON payload. chat.js is
    // expected to detect that in `resolveToolBubble`, parse the JSON,
    // and call `renderWeatherWidget` so the user gets a compact card
    // instead of scanning a prose paragraph. This substring-level
    // guard catches a refactor that drops the wiring silently — the
    // helper function, the detection branch, and the icon map entry
    // all have to be present together for the widget to render.
    let base = serve_once().await;
    // 6c-2 split: the widget + tool-result wiring live in
    // /static/chat/tools.js, the stream-end deferral in
    // /static/chat/stream.js, pure helpers in /static/chat/text.js —
    // the substring guards below search the concatenation.
    let mut body = String::new();
    for path in [
        "/static/chat/tools.js",
        "/static/chat/stream.js",
        "/static/chat/text.js",
    ] {
        let mod_src = reqwest::get(format!("{base}{path}"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        body.push_str(&mod_src);
        body.push('\n');
    }

    assert!(
        body.contains("function renderWeatherWidget("),
        "chat/tools.js is missing `renderWeatherWidget(...)`. The get_weather tool will fall back to the summary-only tool bubble and the structured card never renders."
    );
    assert!(
        body.contains("function conditionEmoji("),
        "chat modules are missing `conditionEmoji(...)`. Without the emoji lookup the widget has no icons."
    );
    assert!(
        body.contains("name === \"get_weather\""),
        "chat/tools.js no longer keys the weather widget path on `name === \"get_weather\"`. The widget will not render (or will render for every tool)."
    );
    assert!(
        body.contains("renderWeatherWidget(entry,"),
        "chat/tools.js does not call `renderWeatherWidget(entry, ...)` from inside the `name === \"get_weather\"` branch. The card is wired but never attached."
    );
    assert!(
        body.contains("get_weather: \""),
        "TOOL_ICON map is missing the get_weather icon. The header bubble falls back to the generic wrench glyph."
    );
    // The widget finalizes the assistant bubble on `get_weather`
    // success: a short one-line acknowledgment ("Voici les
    // informations demandées.") is left visible; a long restatement
    // of the card's fields is replaced with a one-liner hint. The
    // helper + the tool-pending hide + the deferral wiring in
    // streamReply must all be present together.
    assert!(
        body.contains("function finalizeAssistantForToolResult("),
        "chat/tools.js is missing `finalizeAssistantForToolResult(...)`. The assistant prose bubble stays full-length after a successful get_weather and the widget loses visibility behind it."
    );
    assert!(
        body.contains("function setAssistantToolPending("),
        "chat/tools.js is missing `setAssistantToolPending(...)`. The 'let me check…' LLM preamble bleeds through during the tool run; the widget should be the visual focus."
    );
    assert!(
        body.contains("weatherFinalizeEl"),
        "chat modules no longer defer weather finalization to stream end (chat/stream.js `finally` + chat/tools.js `resolveToolBubble`). Mid-stream judging of the LLM's prose would clobber tokens still being written after the tool result."
    );
    assert!(
        body.contains("chat-message--weather-replaced"),
        "chat/tools.js no longer marks the finalized assistant bubble with `chat-message--weather-replaced`. The CSS rule in style.css loses its target and the bubble re-renders the prose."
    );
    assert!(
        body.contains("chat-message--tool-pending"),
        "chat/tools.js no longer marks the assistant bubble with `chat-message--tool-pending` while the tool runs. The 'Préparation…' placeholder no longer hides the streaming prose."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_places_weather_card_outside_the_tool_trace() {
    // docs/ui_features.md §4.6.3 requires the weather card to live
    // OUTSIDE the tool trace `<details class="chat-message__tool-usage">`.
    // An earlier revision tucked the card inside the `<details>`, so
    // collapsing the tool summary silently hid the answer — exactly
    // the UX regression this guard exists to prevent. The card is
    // tracked on `assistantEl._weatherCards` so `applyMarkdown` can
    // re-insert it after the per-tick `innerHTML = ""` reset (the
    // card is a direct child of the bubble, not inside any container
    // that `applyMarkdown` re-mounts).
    let base = serve_once().await;
    // 6c-2 split: renderWeatherWidget lives in chat/tools.js, the
    // applyMarkdown re-mount in chat/render.js.
    let tools = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let render = reqwest::get(format!("{base}/static/chat/render.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let body = format!("{tools}\n{render}");

    // The renderWeatherWidget function must find the enclosing tool
    // card host via .closest() and insert the card as a sibling
    // of it — not as a child via `parentEl.insertAdjacentElement`.
    assert!(
        body.contains("parentEl.closest(\".chat-tool-card-host\")"),
        "chat/tools.js `renderWeatherWidget` no longer looks up the enclosing tool card host via .closest(). Per docs/ui_features.md §4.6.3 the weather card must live as a sibling of the tool card so collapsing it doesn't hide the answer."
    );

    // The card must NOT be inserted via `parentEl.insertAdjacentElement`,
    // which would put it inside the <details> (parentEl is the
    // `.chat-tool-bubble` div whose direct parent is the <details>).
    // The test counts occurrences of the bare call as a substring
    // outside a comment; a real regression would re-introduce it.
    // We accept it ONLY inside the trailing "previous layout" comment.
    let adjacent_after = body.matches("parentEl.insertAdjacentElement").count();
    assert!(
        adjacent_after <= 1,
        "chat modules call `parentEl.insertAdjacentElement` {adjacent_after} times — once would still put the weather card inside the <details>, which collapses it with the tool summary."
    );

    // The `_weatherCards` tracking array is the contract that lets
    // `applyMarkdown` re-insert the card after every `innerHTML = ""`.
    // Both the render path and the re-mount path must reference it.
    assert!(
        body.contains("_weatherCards"),
        "chat modules no longer track weather cards in `assistantEl._weatherCards`. Without it, `applyMarkdown`'s per-tick `innerHTML = \"\"` reset silently drops the card between streaming ticks."
    );

    // `applyMarkdown` must re-insert the tracked cards alongside
    // `_toolUsageEls`. The streaming tick path runs many times per
    // reply; losing the re-mount would make the card flicker in/out
    // on every delta.
    assert!(
        body.contains("bubbleEl._weatherCards"),
        "chat/render.js `applyMarkdown` does not re-insert tracked weather cards after its `innerHTML = \"\"` reset. Without this, the card disappears between streaming ticks and only reappears once streaming stops."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn css_carries_weather_card_rules() {
    // The weather widget relies on `.chat-weather-card` and the
    // responsive collapse to a single-column day strip below 520px.
    // A future CSS refactor that drops either rule would leave the
    // widget unstyled or horizontally scrolling on narrow viewports.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        css.contains(".chat-weather-card"),
        "style.css no longer defines `.chat-weather-card`. The widget has no styling and renders as an unstyled block."
    );
    assert!(
        css.contains("chat-weather-card__days"),
        "style.css is missing the `.chat-weather-card__days` rule. The 3-day forecast strip is unstyled."
    );
    assert!(
        css.contains("chat-weather-card__wind"),
        "style.css is missing the dedicated `.chat-weather-card__wind` row. The user can't see wind at a glance."
    );
    assert!(
        css.contains("@media (max-width: 520px)") && css.contains("grid-template-columns: 1fr"),
        "style.css is missing the <=520px collapse to a single-column day strip. Mobile users see a horizontally scrolling widget."
    );
    assert!(
        css.contains("chat-message--weather-replaced"),
        "style.css is missing the `.chat-message--weather-replaced` rule. The suppressed assistant bubble reverts to the full prose look after a get_weather success."
    );
    assert!(
        css.contains("chat-message--tool-pending")
            && css.contains("display: none")
            && css.contains("chat-message__tool-loading"),
        "style.css is missing the `.chat-message--tool-pending` rule that hides the LLM's accumulating prose while a tool runs. The 'let me check…' preamble bleeds through."
    );
    // Regression guard: the weather widget is injected as a child of the
    // assistant bubble right after the `<details>` tool trace, but the
    // `chat-message--tool-pending` class stays on the bubble until the
    // SSE stream ends. The hide-everything-while-pending rule has to
    // exempt `.chat-weather-card` so the widget stays visible to the
    // user while the LLM still streams the post-tool preamble (or while
    // the stream is just slow to close). Without this exemption the
    // weather card renders as `display: none` and the user sees an
    // empty bubble where the widget should be.
    //
    // The check looks for the actual selector fragment, not just the
    // presence of both class names: a future CSS split that defines
    // `.chat-message--tool-pending { display: none }` on one line and
    // `.chat-weather-card { ... }` on another would satisfy a naive
    // `contains` check but still leave the bug in place.
    //
    // We walk every top-level rule and require that the same rule
    // (selector + body) carries BOTH the `.chat-message--tool-pending`
    // class on the selector side AND the `:not(.chat-weather-card)`
    // exemption on the same selector. The `display: none` body is
    // implied by the existing earlier assertion that this rule exists.
    //
    // Implementation note: we reset `rule` on the *closing* `}` of
    // each top-level rule, not on the opening `{`, so the selector
    // chars (which arrive before the `{`) survive into the captured
    // rule. Clearing on `{` would discard them and the check would
    // miss the actual selector.
    let mut tool_pending_rule_has_weather_exemption = false;
    let mut depth = 0;
    let mut rule = String::new();
    for ch in css.chars() {
        if ch == '{' {
            depth += 1;
            rule.push(ch);
            continue;
        }
        if ch == '}' {
            rule.push(ch);
            depth -= 1;
            if depth == 0 {
                if rule.contains("chat-message--tool-pending")
                    && rule.contains(":not(.chat-weather-card)")
                {
                    tool_pending_rule_has_weather_exemption = true;
                    break;
                }
                rule.clear();
            }
            continue;
        }
        rule.push(ch);
    }
    assert!(
        tool_pending_rule_has_weather_exemption,
        "style.css hides every non-`<details>` child of `.chat-message--tool-pending`; the weather widget card is not in the `:not(...)` exemption list and gets `display:none` while the tool trace and the prose stay visible."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn css_carries_tools_footer_rules() {
    // The compact tool-footer (plan
    // `.kilo/plans/1791229183545-tool-bubble-footer-pill.md`)
    // relies on a chain of BEM class names that JS produces in
    // `ensureToolsFooter` / `appendToolBubble`. A future CSS
    // refactor that drops any of them would break the footer:
    // the user would see a layout regression where tool calls
    // either disappear entirely or stack back into the old
    // per-tool `<details>` pile. The assertions below guard the
    // contract.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        css.contains(".chat-message__tools-summary"),
        "style.css no longer defines `.chat-message__tools-summary`. The per-bubble tools footer is unstyled."
    );
    assert!(
        css.contains(".chat-message__tool-entry"),
        "style.css no longer defines `.chat-message__tool-entry`. Per-tool entries collapse back to default `<details>` styling."
    );
    assert!(
        css.contains(".chat-tool-caption"),
        "style.css no longer defines `.chat-tool-caption`. The human-readable one-line caption reverts to the default block flow and breaks the summary layout."
    );
    assert!(
        css.contains(".chat-tool-args") && css.contains(".chat-tool-result"),
        "style.css is missing one of `.chat-tool-args` / `.chat-tool-result`. The JSON toggle elements fall back to default `<details>` look and the layout breaks."
    );
    assert!(
        css.contains(".chat-approval-card"),
        "style.css is missing the `.chat-approval-card` block. The inline approval card renders unstyled (no padding, no left accent border)."
    );
    assert!(
        css.contains("chat-approval-card__button--allow")
            && css.contains("chat-approval-card__button--always")
            && css.contains("chat-approval-card__button--deny"),
        "style.css is missing one of the three button variants (--allow / --always / --deny). At least one approval button falls back to the default browser look."
    );

    // Widget-only bubble: 🔊 replay must be hidden via CSS.
    assert!(
        css.contains("chat-message--widget-only")
            && css.contains(".chat-message-replay")
            && css.contains("display: none"),
        "style.css is missing the `.chat-message--widget-only .chat-message-replay` `display: none` rule. The replay button stays visible on widget-only bubbles, which is the exact regression the user reported."
    );

    // The `--tool-pending` exemption list must keep the new
    // tools footer + approval card visible (same walker logic
    // as `css_carries_weather_card_rules`).
    let mut tool_pending_rule_has_footer_exemption = false;
    let mut depth = 0;
    let mut rule = String::new();
    for ch in css.chars() {
        if ch == '{' {
            depth += 1;
            rule.push(ch);
            continue;
        }
        if ch == '}' {
            rule.push(ch);
            depth -= 1;
            if depth == 0 {
                if rule.contains("chat-message--tool-pending")
                    && rule.contains(":not(.chat-message__tools-summary)")
                    && rule.contains(":not(.chat-approval-card)")
                {
                    tool_pending_rule_has_footer_exemption = true;
                    break;
                }
                rule.clear();
            }
            continue;
        }
        rule.push(ch);
    }
    assert!(
        tool_pending_rule_has_footer_exemption,
        "style.css hides every non-tool child of `.chat-message--tool-pending`; the new tools footer (`.chat-message__tools-summary`) and the approval card (`.chat-approval-card`) are not in the `:not(...)` exemption list and become invisible while a tool is in flight — the user can't see what the LLM is doing."
    );
}

/// Regression guard for the "footer invisible after applyMarkdown
/// wipe" bug. `applyMarkdown` runs `bubbleEl.innerHTML = …` on
/// every streaming tick — the wipe disconnects the footer (and
/// its per-tool entries) from the DOM, leaving the JS references
/// on `bubbleEl._toolsFooterEl` orphaned. The re-mount step must
/// NOT be guarded by `_toolsFooterEl.isConnected` (which would be
/// `false` right after the wipe) and MUST use `insertBefore` so
/// the footer lands just before the replay button (the position
/// the user expects from the live stream).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_remounts_tools_footer_after_apply_markdown_wipe() {
    let base = serve_once().await;
    // 6c-2 split: applyMarkdown lives in chat/render.js (the tools
    // footer itself is built by chat/tools.js).
    let body = reqwest::get(format!("{base}/static/chat/render.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // The footer must be tracked on the bubble as `_toolsFooterEl`
    // so applyMarkdown can re-insert it after every wipe.
    assert!(
        body.contains("_toolsFooterEl"),
        "chat/render.js no longer tracks the tools footer on `bubbleEl._toolsFooterEl`. `applyMarkdown`'s per-tick `innerHTML = \"\"` reset wipes the footer (and its per-tool entries) along with the prose, leaving the user with no UI affordance for the tools that ran."
    );

    // The re-mount block must NOT be guarded by `isConnected`. After
    // the innerHTML wipe, the footer is detached and `isConnected`
    // is `false` — a guard skips the re-mount and the footer never
    // comes back. The user reported exactly this symptom: "je ne
    // vois rien dans l'UI, je vois juste la réponse".
    let mut apply_markdown_re_mounts_footer = false;
    let mut depth = 0;
    let mut block = String::new();
    for ch in body.chars() {
        if ch == '{' {
            depth += 1;
            block.push(ch);
            continue;
        }
        if ch == '}' {
            block.push(ch);
            depth -= 1;
            if depth == 0 {
                if block.contains("_toolsFooterEl")
                    && block.contains("insertBefore")
                    && !block.contains("_toolsFooterEl.isConnected")
                {
                    apply_markdown_re_mounts_footer = true;
                    break;
                }
                block.clear();
            }
            continue;
        }
        block.push(ch);
    }
    assert!(
        apply_markdown_re_mounts_footer,
        "chat/render.js `applyMarkdown` re-mount of `_toolsFooterEl` is either missing, guarded by `_toolsFooterEl.isConnected` (which is `false` right after the innerHTML wipe), or uses `appendChild` without `insertBefore`. The footer must be re-mounted unconditionally after the per-tick `innerHTML = \"\"` so the user can see the tools that ran — see the bug report from the user where only the final assistant text was visible."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn css_pins_inline_voice_graph_to_natural_height() {
    // The Discussion-mode voice oscilloscope (docs/ui_features.md
    // §4.10) lives inside `#chat-messages`, a flex column container
    // whose total content regularly exceeds the `max-height: 65vh`
    // cap. With `flex-shrink: 1` (the default for flex items), the
    // flex algorithm compresses the widget to the height of its
    // tallest unbreakable child (~17px for the voice-graph-header
    // pill) and clips the canvas. That's exactly the regression
    // the user reported: "le widget… il n'est plus assez haut et on
    // perd une partie du contenu à l'affichage".
    //
    // `flex-shrink: 0` on the inline variant keeps the widget at
    // its natural ~124px height so the canvas is fully visible.
    // The cost — the widget always reserves its full height inside
    // the scroll container — is intentional: sticky bottom then
    // keeps it pinned to the visible bottom edge.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // Look at the rule body for `.voice-graph--inline` and require
    // `flex-shrink: 0` to be present in the same rule body. We walk
    // top-level rules so a future refactor that splits the inline
    // variant across multiple selectors can't silently drop the
    // guard.
    let mut inline_rule_has_flex_shrink_zero = false;
    let mut depth = 0;
    let mut rule = String::new();
    for ch in css.chars() {
        if ch == '{' {
            depth += 1;
            rule.push(ch);
            continue;
        }
        if ch == '}' {
            rule.push(ch);
            depth -= 1;
            if depth == 0 {
                if rule.contains("voice-graph--inline") && rule.contains("flex-shrink: 0") {
                    inline_rule_has_flex_shrink_zero = true;
                    break;
                }
                rule.clear();
            }
            continue;
        }
        rule.push(ch);
    }
    assert!(
        inline_rule_has_flex_shrink_zero,
        "style.css is missing `flex-shrink: 0` on the `.voice-graph--inline` rule. Without it, the flex algorithm compresses the widget down to the height of its voice-graph-header pill and clips the canvas — the user reports the oscilloscope losing part of its content as soon as the conversation is long enough to scroll."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn html_mounts_two_distinct_voice_graph_instances() {
    // The voice oscilloscope is documented as a "reusable widget, not a
    // single shared DOM node" (docs/ui_features.md §1.3): Transcript
    // mode mounts its instance at the top of the transcript view and
    // Discussion mode mounts its own instance inline inside
    // `#chat-messages` as a voice bubble (§4.10). A regression that
    // collapses the two back into a single shared element would break
    // the per-mode placement contract.
    //
    // We assert against the served HTML: both `id`s must exist, the
    // Transcript instance must sit inside `#view-transcript`, and the
    // Discussion instance must sit inside `#chat-messages`. We also
    // assert that no legacy `#voice-graph-shared` id remains — a
    // rename that left the old id dangling would mean the JS still
    // points at a now-stale element and the widget is invisible.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        html.contains(r#"id="voice-graph-transcript""#),
        "index.html no longer carries the Transcript-mode voice-graph instance. docs/ui_features.md §1.3 requires the widget to be mounted at the top of the transcript view; removing it would leave Transcript mode with no oscilloscope."
    );
    assert!(
        html.contains(r#"id="voice-graph-discussion""#),
        "index.html no longer carries the Discussion-mode voice-graph instance. docs/ui_features.md §4.10 requires the widget to be mounted inline as a voice bubble inside `#chat-messages`; removing it would leave Discussion mode with no oscilloscope."
    );
    assert!(
        !html.contains("voice-graph-shared"),
        "index.html still references the legacy `voice-graph-shared` id. Per docs/ui_features.md §1.3 the oscilloscope is a reusable widget, not a single shared DOM node — both modes must own their own instance."
    );

    // The Transcript instance must live inside the Transcript view.
    let transcript_view_start = html
        .find(r#"id="view-transcript""#)
        .expect("index.html is missing #view-transcript");
    let transcript_view_end = html[transcript_view_start..]
        .find("</main>")
        .map(|i| transcript_view_start + i)
        .expect("index.html is missing the closing </main> for #view-transcript");
    let transcript_graph_pos = html[transcript_view_start..transcript_view_end]
        .find(r#"id="voice-graph-transcript""#)
        .unwrap_or_else(|| panic!(
            "#voice-graph-transcript must be mounted inside #view-transcript per docs/ui_features.md §1.3, but it was placed outside the Transcript view."
        ));
    // The Transcript voice-graph must appear above the toolbar so it
    // sits "above the controls" (spec §1.3) — guard against a future
    // refactor that moves it to the bottom of the view.
    let controls_pos = html[transcript_view_start..transcript_view_end]
        .find(r#"class="controls""#)
        .expect("index.html is missing the Transcript-mode `.controls` section");
    assert!(
        transcript_graph_pos < controls_pos,
        "#voice-graph-transcript must be mounted above the Transcript-mode `.controls` per docs/ui_features.md §1.3; it was placed below them."
    );

    // The Discussion instance must live inside #chat-messages so it
    // scrolls with the conversation and sits "in the same scroll
    // context as the user / assistant turns" (spec §4.10).
    let chat_messages_start = html
        .find(r#"id="chat-messages""#)
        .expect("index.html is missing #chat-messages");
    let chat_messages_end = html[chat_messages_start..]
        .find("</div>")
        .map(|i| chat_messages_start + i)
        .expect("index.html is missing the closing </div> for #chat-messages");
    assert!(
        html[chat_messages_start..chat_messages_end].contains(r#"id="voice-graph-discussion""#),
        "#voice-graph-discussion must be mounted inside #chat-messages per docs/ui_features.md §4.10. Mounting it elsewhere (e.g. above or below the conversation) breaks the per-mode placement contract."
    );
    // The inline instance must carry the `voice-graph--inline` modifier
    // so the CSS can opt the bubble out of `#chat-messages`'s flex
    // `gap` (otherwise a hidden bubble leaves a phantom 0.75rem
    // below the last visible message).
    assert!(
        html.contains(r#"class="voice-graph voice-graph--inline"#),
        "Discussion-mode voice-graph must carry the `voice-graph--inline` modifier so the CSS removes it from the `#chat-messages` flex flow when hidden."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_and_chat_point_at_per_mode_voice_graph_ids() {
    // Both frontends must point their `AudioCapture` at the
    // per-mode voice-graph id, not the old shared id. A regression
    // that left a JS reference on `voice-graph-shared*` would mean
    // `$("voice-graph-shared-canvas")` returns null and the canvas
    // never draws — a silent UI regression that is hard to spot
    // without booting the browser.
    let base = serve_once().await;

    let app = reqwest::get(format!("{base}/static/app.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        app.contains("voice-graph-transcript-canvas")
            && app.contains("voice-graph-transcript-level")
            && app.contains(r#"$("voice-graph-transcript")"#),
        "app.js does not wire the Transcript-mode AudioCapture to its per-mode voice-graph ids. The canvas/level/graph references must all point at #voice-graph-transcript-* so the waveform renders in the transcript view."
    );
    assert!(
        !app.contains("voice-graph-shared"),
        "app.js still references the legacy `voice-graph-shared` id. The Transcript instance must use its own per-mode id."
    );

    let chat = reqwest::get(format!("{base}/static/chat.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // The Discussion-mode AudioCapture is constructed lazily (see
    // `initAudioCaptureOnce` in chat.js — it lives inside
    // `<template id="app-shell-template">` so constructing it at
    // module top-level would crash on a null `cfg.buttonEl`).
    // We accept either the `$("…")` shorthand or the
    // `document.getElementById("…")` form.
    let uses_discussion_ids = |src: &str| {
        (src.contains("voice-graph-discussion-canvas")
            || src.contains("getElementById(\"voice-graph-discussion-canvas\")"))
            && (src.contains("voice-graph-discussion-level")
                || src.contains("getElementById(\"voice-graph-discussion-level\")"))
            && (src.contains("voice-graph-discussion")
                || src.contains("getElementById(\"voice-graph-discussion\")"))
    };
    assert!(
        uses_discussion_ids(&chat),
        "chat.js does not wire the Discussion-mode AudioCapture to its per-mode voice-graph ids. Per docs/ui_features.md §4.10 the Discussion instance must use its own canvas/level/graph ids so the inline voice bubble in #chat-messages renders independently of the Transcript view."
    );
    assert!(
        !chat.contains("voice-graph-shared"),
        "chat.js still references the legacy `voice-graph-shared` id. The Discussion instance must use its own per-mode id, not the shared one."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_preserves_inline_voice_graph_across_history_rehydrate() {
    // The Discussion-mode voice oscilloscope (docs/ui_features.md
    // §4.10) lives as a direct child of `#chat-messages`. Since 6c-2
    // `#chat-messages` is a Vue mount (chat-messages-view.js): mounting
    // replaces the container's innerHTML, so without a preservation
    // step that reset orphans the voice-graph element and the
    // `AudioCapture`'s `graphEl` reference silently dangles. Clicking
    // Record then toggles `is-hidden` on a detached node and the
    // recording UI never appears.
    //
    // The contract now lives in the view module:
    //   1. `mountMessagesView` captures the `.voice-graph--inline`
    //      element *before* `mountApp` and re-appends it right after.
    //   2. A watcher on the store re-pins it as the last child after
    //      every render, so `position: sticky; bottom: 0` keeps
    //      matching the bottom of the scroll container across turns.
    // `ensureInlineVoiceGraphAtEnd` (chat/render.js) remains as the
    // imperative fallback for appends outside the v-for.
    let base = serve_once().await;
    let view = reqwest::get(format!("{base}/static/chat-messages-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let render = reqwest::get(format!("{base}/static/chat/render.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        view.contains("savedVoiceGraph = el.querySelector(\".voice-graph--inline\")"),
        "chat-messages-view.js does not capture the inline voice-graph before mounting on `#chat-messages`, so the mount's innerHTML replacement orphans the AudioCapture's `graphEl` reference. Per docs/ui_features.md §4.10 the discussion voice-graph must survive the mount; without this guard, clicking Record in Discussion mode shows no waveform."
    );
    assert!(
        view.contains("appendChild(savedVoiceGraph)"),
        "chat-messages-view.js does not re-append the captured inline voice-graph after mount / after renders. Without this, `#chat-messages` ends up without the voice-graph on every session switch / boot, and the recording UI never appears."
    );
    assert!(
        render.contains("function ensureInlineVoiceGraphAtEnd("),
        "chat/render.js is missing `ensureInlineVoiceGraphAtEnd()`. The inline voice-graph must be re-pinnable to the last child of `#chat-messages` so the CSS `position: sticky; bottom: 0` continues to match the bottom of the chat-messages scroll container."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_messages_view_mounts_keyed_list_with_streaming_island() {
    // 6c-2 contract: `#chat-messages` is a keyed `v-for` over
    // `store.chat.messages` (source of truth in store.js), bubble
    // content goes through the DOMPurify-backed `Markdown` component,
    // and the streaming assistant reply is an imperative island
    // (`store.chat.streaming` + `ref="streamEl"`) exposed via the
    // `chatMessagesView` module export so per-token writes never re-patch
    // the list. The view's script tag must precede chat.js so the mount
    // runs before chat.js's `app-shell-mounted` listeners (the audio
    // capture then grabs the Vue-rendered voice-graph element).
    let base = serve_once().await;
    let view = reqwest::get(format!("{base}/static/chat-messages-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        view.contains("v-for=\"m in viewMessages\"") && view.contains(":key=\"m.id\""),
        "chat-messages-view.js lost the keyed `v-for` over the store messages — the 6c-2 list contract is broken."
    );
    assert!(
        view.contains("store.chat.streaming")
            && view.contains("ref=\"streamEl\"")
            && view.contains("export const chatMessagesView"),
        "chat-messages-view.js lost the streaming island (`store.chat.streaming` + `ref=\"streamEl\"`) or the `chatMessagesView` export."
    );
    assert!(
        view.contains("<Markdown"),
        "chat-messages-view.js no longer renders assistant bubbles through the `Markdown` component (DOMPurify) — raw text would bypass sanitization or HTML would reach the DOM unsanitized."
    );

    let store = reqwest::get(format!("{base}/static/store.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        store.contains("messages: []")
            && store.contains("streaming: null")
            && store.contains("chatRuntime"),
        "store.js lost the `chat` slice (messages / streaming) or the non-reactive `chatRuntime` handle table."
    );

    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let view_pos = html
        .find("/static/chat-messages-view.js")
        .expect("index.html does not reference chat-messages-view.js");
    let chat_pos = html
        .find("/static/chat.js\"")
        .expect("index.html does not reference chat.js");
    assert!(
        view_pos < chat_pos,
        "index.html loads chat-messages-view.js AFTER chat.js — the messages mount must run first on `app-shell-mounted` so chat.js's audio init resolves the Vue-rendered voice-graph element."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v_html_only_inside_safe_html_markdown_components() {
    // Invariant S1: `v-html` may only appear inside the `SafeHtml` /
    // `Markdown` components in vue-components.js (the DOMPurify choke
    // point). Any other first-party file carrying `v-html` would feed
    // unsanitized HTML to the DOM.
    let base = serve_once().await;
    for path in [
        "/static/chat-messages-view.js",
        "/static/chat.js",
        "/static/chat/render.js",
        "/static/chat/stream.js",
        "/static/chat/tools.js",
        "/static/chat/sessions.js",
        "/static/chat/location.js",
        "/static/chat/messages.js",
        "/static/store.js",
    ] {
        let body = reqwest::get(format!("{base}{path}"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            !body.contains("v-html"),
            "{path} carries a `v-html` directive — S1 violation: only vue-components.js (SafeHtml/Markdown, DOMPurify) may use v-html."
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_js_exposes_srt_vtt_json_builders() {
    // The export dropdown is wired to four pure functions inside
    // `app.js`: `buildSrt`, `buildVtt`, `buildJson`, `buildTxt`. A
    // future refactor that drops one of them would silently break
    // the matching menu item (the user clicks and nothing happens).
    // Substring-level guard against that.
    let base = serve_once().await;
    let app = reqwest::get(format!("{base}/static/app.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        app.contains("function buildSrt("),
        "app.js is missing `buildSrt()`. The SubRip export will produce an empty file."
    );
    assert!(
        app.contains("function buildVtt("),
        "app.js is missing `buildVtt()`. The WebVTT export will produce an empty file."
    );
    assert!(
        app.contains("function buildJson("),
        "app.js is missing `buildJson()`. The structured export will produce an empty file."
    );
    assert!(
        app.contains("function buildTxt("),
        "app.js is missing `buildTxt()`. The legacy plain-text export stops working."
    );
    // SRT/VTT must format timestamps with the millisecond separator
    // the spec requires. Both functions delegate to a single
    // `formatSrtTimestamp` helper that swaps the comma for a dot in
    // VTT; pin both halves of that contract so a future copy/paste
    // refactor does not regress them.
    assert!(
        app.contains("WEBVTT"),
        "buildVtt() no longer emits the `WEBVTT` magic header required by the WebVTT spec."
    );
    assert!(
        app.contains(".replace(\",\", \".\")"),
        "formatVttTimestamp is missing the comma→dot swap that differentiates SRT from WebVTT timestamps."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_wires_download_dropdown_to_exporters() {
    // The four export formats are rendered into the `<details>` dropdown
    // by the shared DropdownMenu component (transcript-view.js) as
    // `data-format` attributes; `app.js` reads them back via
    // `[data-format]`. A refactor that uses a different selector
    // (e.g. `<button>` + JSON) would break the click handler. Since the
    // Vue migration the menu entries live in transcript-view.js's
    // EXPORT_ITEMS, so the formats are pinned against that module and
    // the host against index.html.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let view_js = reqwest::get(format!("{base}/static/transcript-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    for fmt in ["txt", "srt", "vtt", "json"] {
        assert!(
            view_js.contains(&format!("format: \"{fmt}\"")),
            "transcript-view.js is missing the `{fmt}` menu entry. The download dropdown will not offer this format."
        );
    }
    assert!(
        html.contains("id=\"download-menu\"") && html.contains("id=\"download-menu-host\""),
        "index.html is missing the `#download-menu` / `#download-menu-host` wrapper. The dropdown cannot be rendered or enabled/disabled by app.js."
    );
    assert!(
        view_js.contains("menuId: \"download-menu\""),
        "transcript-view.js must pass `menuId: \"download-menu\"` so the rendered <details> keeps the id app.js queries."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_js_passes_segments_to_on_final_transcript() {
    // `app.js` derives SRT/VTT timing from the per-chunk `segments[]`
    // carried in each `FinalTranscript`. If `audio.js` ever stops
    // surfacing that array to the callback (e.g. someone "cleans up"
    // the unused 4th argument), every caption export becomes empty.
    // Substring-level guard against that.
    let base = serve_once().await;
    let audio = reqwest::get(format!("{base}/static/audio.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        audio.contains("onFinalTranscript?.(p.text, p.lang, latencyMs, p.segments)"),
        "audio.js no longer forwards `p.segments` to `onFinalTranscript`. The SRT/VTT/JSON exporters will produce empty files."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidebar_auth_buttons_respect_hidden() {
    // Regression: the sidebar footer renders `#auth-pill-action`
    // ("Sign in") and `#auth-pill-logout` with a Vue `:hidden` binding,
    // but `.auth-pill` / `.auth-pill-action` set an author `display`
    // which beats the user-agent `[hidden] { display: none }` rule —
    // so a logged-in user still saw "Sign in" next to "Sign out".
    // The bindings must exist in the markup AND style.css must
    // re-assert `[hidden]` for those selectors.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        html.contains("id=\"auth-pill-action\"") && html.contains(":hidden=\"!!authUser\""),
        "index.html must bind `:hidden` on `#auth-pill-action` so the Sign in button disappears when logged in."
    );
    assert!(
        html.contains("id=\"auth-pill-logout\"") && html.contains(":hidden=\"!authUser\""),
        "index.html must bind `:hidden` on `#auth-pill-logout` so the Sign out button only shows when logged in."
    );
    assert!(
        css.contains(".auth-pill[hidden]"),
        "style.css must re-assert the `[hidden]` rule for `.auth-pill` — the author `display: inline-flex` on `.auth-pill` otherwise overrides the user-agent `[hidden]` rule."
    );
    assert!(
        css.contains(".auth-pill-action[hidden]"),
        "style.css must re-assert the `[hidden]` rule for `.auth-pill-action` for the same reason."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn integration_editor_host_stays_attached_on_close() {
    // Regression: `finishClose` used to `host.remove()` the persistent
    // `#integration-editor-host`, detaching the Vue mount from the
    // document. The next `openEditor` then found no host, returned a
    // null handle, and `handle.prefill(...)` threw while the refetch
    // still hit the network — the drawer never reopened. The host must
    // be returned to the body (hidden), and the caller must guard the
    // null handle.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/integrations.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        !js.contains("host.remove()"),
        "integrations.js must not detach `#integration-editor-host` on close — a detached host breaks the next openEditor."
    );
    assert!(
        js.contains("document.body.appendChild(host)"),
        "integrations.js must return the editor host to the body on close so the persistent Vue mount stays reachable."
    );
    assert!(
        js.contains("if (!handle) return;"),
        "openIntegrationEditor must guard against a null handle instead of calling `handle.prefill`."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vue_mounted_reply_language_select_skips_combo() {
    // Regression: `#chat-reply-language` lives inside the
    // `#settings-privacy` Vue mount. Without `data-combo-skip`,
    // `nagentCombo.enhanceAll` wraps it in a combo button, and the next
    // Vue re-render restores the bare `<select>` (hidden by the combo),
    // so clicking the field opens nothing. Selects inside a Vue mount
    // must always carry `data-combo-skip`.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let tag = html
        .split("\n")
        .find(|l| l.contains("id=\"chat-reply-language\""))
        .unwrap_or_else(|| panic!("index.html is missing `#chat-reply-language`"));
    assert!(
        tag.contains("data-combo-skip"),
        "the `#chat-reply-language` select sits inside the `#settings-privacy` Vue mount and must carry `data-combo-skip`, otherwise the combo wrapper is wiped by the next Vue patch and the dropdown stops opening."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_combo_button_label_tracks_selection() {
    // Regression: the combo button label is a computed that read only
    // `select.value` — a non-reactive DOM property — so it evaluated
    // once at mount and the button stayed "(no models)" forever even
    // after picking a model (the dropdown highlight worked because it
    // uses the reactive `selected` ref). The label must read through
    // `selected.value`.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/chat-model-combo.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        js.contains("selected.value || select.value"),
        "chat-model-combo.js button label must be computed from the reactive `selected` ref (with the raw select value as fallback), not from `select.value` alone — the latter is not reactive and the button never updated."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_mounts_shortcuts_modal() {
    // The `?` help modal lives at the bottom of `index.html`. It must
    // be present, hidden by default (`hidden` attribute), and expose
    // `role="dialog"` so screen readers announce it. The static
    // markup is the only place we keep the user-facing list — it has
    // to mirror the wiring in `shortcuts.js`, hence the paired
    // substring assertions.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        html.contains("id=\"shortcuts-modal\""),
        "index.html is missing the `#shortcuts-modal` dialog wrapper. The `?` shortcut has no surface to open."
    );
    assert!(
        html.contains("role=\"dialog\""),
        "index.html help modal is missing `role=\"dialog\"`. Screen readers will not announce it as a dialog."
    );
    // Every shortcut documented in `shortcuts.js` must appear as a
    // legend entry so the modal stays in sync with the actual
    // bindings. Since the Vue migration (phase 6d) the legend is
    // rendered by `shortcuts-view.js` from its `groups` data array, so
    // the markers are pinned against that served module instead of the
    // static HTML. Pinning marker strings rather than the wording keeps
    // the test stable through copy tweaks.
    let view_js = reqwest::get(format!("{base}/static/shortcuts-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for marker in [
        "Toggle recording",
        "Toggle voice recording",
        "Stop an in-flight",
        "Export the current transcript",
    ] {
        assert!(
            view_js.contains(marker),
            "shortcuts-view.js help modal legend is missing the `{marker}` entry. The legend has drifted from the keyboard wiring in shortcuts.js."
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandboxes_view_has_split_diff_toggle() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/sandboxes-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("renderSplitHunks"),
        "sandboxes-view.js is missing renderSplitHunks — the split diff renderer was not added."
    );
    assert!(
        js.contains("sandbox-diff-view-toggle"),
        "sandboxes-view.js is missing the side-by-side toggle button."
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains("sandbox-diff-split"),
        "style.css is missing .sandbox-diff-split rules."
    );
    assert!(
        css.contains(".sandbox-diff-line.diff-del"),
        "style.css is missing the unified-view deletion row band."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_explorer_renders_deleted_lines_as_rows() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/sandbox-explorer.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("buildDeletedRow"),
        "sandbox-explorer.js is missing buildDeletedRow — removed lines must render as their own red rows."
    );
    assert!(
        !js.contains("explorer-delim-marker"),
        "sandbox-explorer.js still renders the old 3px deletion tick — removed lines must be full rows."
    );
    assert!(
        js.contains("renderSplitHunks") && js.contains("buildSplitRows"),
        "sandbox-explorer.js is missing the shared side-by-side diff renderer."
    );
    assert!(
        js.contains("explorer-split-btn"),
        "sandbox-explorer.js is missing the file-pane view-mode toggle button."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_timeline_toggle_and_container() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"chat-timeline-toggle\""),
        "index.html is missing #chat-timeline-toggle button."
    );
    assert!(
        html.contains("id=\"chat-timeline\""),
        "index.html is missing #chat-timeline container."
    );
    assert!(
        html.contains("/static/chat-timeline.js"),
        "index.html does not load /static/chat-timeline.js."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_suggestions_container_and_script() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"chat-suggestions\""),
        "index.html is missing #chat-suggestions container."
    );
    assert!(
        html.contains("/static/chat-suggestions.js"),
        "index.html does not load /static/chat-suggestions.js."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_blueprint_export_import_buttons() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"bp-export-btn\""),
        "index.html is missing #bp-export-btn in the blueprint editor header."
    );
    assert!(
        html.contains("id=\"bp-import-file-btn\""),
        "index.html is missing #bp-import-file-btn in the blueprint list header."
    );
    assert!(
        html.contains("id=\"bp-import-file-input\""),
        "index.html is missing #bp-import-file-input (hidden file input)."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_wraps_app_shell_in_template() {
    // The "global portal" contract: when the server has
    // `auth.enabled = true` and the visitor is anonymous, the
    // chat/voice UI must not appear in the document tree at all.
    // The whole UI lives inside a `<template id="app-shell-template">`
    // and `auth.js` clones it into `#app-root` only after a
    // successful `/api/me` probe. The login modal stays outside
    // the template so the auth flow can run before any UI is
    // mounted.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        html.contains("<template id=\"app-shell-template\""),
        "index.html is missing <template id=\"app-shell-template\">. The app shell must live in an inert template so anonymous users do not see the UI in DevTools."
    );
    assert!(
        html.contains("<div id=\"app-root\">"),
        "index.html is missing the empty <div id=\"app-root\"> mount point where auth.js clones the template."
    );
    // The login modal is intentionally outside the template so it
    // can be shown before the app shell is mounted.
    assert!(
        html.contains("<dialog id=\"login-modal\""),
        "index.html is missing the <dialog id=\"login-modal\"> wrapper. The login modal must live in the body so auth.js can show it before the template is cloned."
    );
    // The Transcript and Discussion views + the shortcuts modal must
    // sit INSIDE the template (not as direct children of <body>),
    // otherwise they are visible to anonymous visitors.
    let template_open = html
        .find("<template id=\"app-shell-template\"")
        .expect("app-shell-template must be present");
    let template_close = html.rfind("</template>").expect("template must be closed");
    assert!(
        template_open < template_close,
        "template open/close markers are out of order"
    );
    for must_be_inside in [
        "<main id=\"view-welcome\"",
        "<main id=\"view-transcript\"",
        "<main id=\"view-discussion\"",
        "id=\"shortcuts-modal\"",
        "id=\"auth-pill\"",
        // A1: the per-session export
        // menu must live inside the template so it does not
        // leak to anonymous visitors on `auth.enabled = true`
        // builds (same rule as the rest of the chat UI).
        "id=\"chat-export-menu\"",
    ] {
        let pos = html
            .find(must_be_inside)
            .unwrap_or_else(|| panic!("index.html is missing `{must_be_inside}`"));
        assert!(
            pos > template_open && pos < template_close,
            "`{must_be_inside}` must live inside <template id=\"app-shell-template\"> so it is absent from the DOM for anonymous users. Found at position {pos}, template spans {template_open}..{template_close}."
        );
    }
    // Conversely, the login modal must live OUTSIDE the template.
    let modal_pos = html
        .find("<dialog id=\"login-modal\"")
        .expect("login modal must be present");
    assert!(
        modal_pos < template_open || modal_pos > template_close,
        "<dialog id=\"login-modal\"> must live outside the app-shell template, but it is inside it."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_js_is_loaded_outside_template() {
    // The auth probe, login form, and mount/unmount logic live in
    // `auth.js`. It is the only script in `index.html` that is
    // loaded directly in the body (outside the template) — every
    // other script (mode.js, chat.js, app.js, shortcuts.js) is
    // inside the template so they only execute after `auth.js`
    // has cloned it.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let auth_tag = "<script type=\"module\" src=\"/static/auth.js\">";
    let pos = html
        .find(auth_tag)
        .unwrap_or_else(|| panic!("index.html is missing `{auth_tag}`"));
    let template_open = html
        .find("<template id=\"app-shell-template\"")
        .expect("app-shell-template must be present");
    let template_close = html.rfind("</template>").expect("template must be closed");
    assert!(
        pos < template_open || pos > template_close,
        "`{auth_tag}` must live outside the app-shell template so it can run before the rest of the UI exists. Found at position {pos}, template spans {template_open}..{template_close}."
    );
    // Verify the auth.js source itself ships the portal pieces.
    let auth_src = reqwest::get(format!("{base}/static/auth.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for marker in [
        "/api/me",
        "login-modal--forced",
        "nagent:logout",
        "window.nagentAuth",
        "app-shell-template",
    ] {
        assert!(
            auth_src.contains(marker),
            "auth.js is missing `{marker}`. The portal contract is incomplete."
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shortcuts_js_loads_and_lists_every_binding() {
    // Pairs with `index_html_mounts_shortcuts_modal`: the JS side
    // must keep every binding it advertises in the help. We check
    // for the actual `keydown` guards so a refactor that drops one
    // (e.g. `Ctrl+S`) fails CI instead of silently breaking the
    // shortcut.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/shortcuts.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    for needle in [
        "e.key === \"?\"",
        "e.key === \"Escape\"",
        "(e.key === \"s\" || e.key === \"S\")",
        "(e.key === \"R\" || e.key === \"r\")",
        "exportCurrentTranscript",
        "isTypingTarget(e.target)",
    ] {
        assert!(
            js.contains(needle),
            "shortcuts.js is missing the binding guarded by `{needle}`. Update the help modal legend at the same time."
        );
    }
    assert!(
        js.contains("shortcuts-modal"),
        "shortcuts.js no longer references the `#shortcuts-modal` element. The `?` key handler has nothing to open."
    );
    // Regression guard for the bug where typing `?` inside the chat
    // textarea popped the help modal over the half-typed message.
    // Pin the helper definition so a future "simplification" that
    // drops it surfaces in CI rather than as a user-visible glitch.
    assert!(
        js.contains("function isTypingTarget("),
        "shortcuts.js is missing the `isTypingTarget` helper. The `?`, `Ctrl+S`, and `Ctrl+Shift+R` shortcuts will pop over focused editable fields (chat textarea, system-prompt textarea, etc.)."
    );
}

/// Regression guard for the "403 on /v1/chat/completions after
/// login" bug.
///
/// The server's `RequireAuth` middleware rejects every state-changing
/// request (POST/PUT/PATCH/DELETE) on a protected route that does
/// not carry the per-session `x-csrf-token` header. The login
/// response hands the token to the SPA via `authState.user.csrf_token`
/// (and the cloned app.js / chat.js / tts.js read it back through
/// `window.nagentAuth.csrfHeaders()`), but a `fetch()` call that
/// builds its own `headers` object without spreading the helper
/// will miss it and be rejected.
///
/// We pin the marker string in every JS module that issues a
/// state-changing fetch to a protected route so a future refactor
/// that drops the spread (or re-introduces a hardcoded `headers`
/// object) is caught in CI instead of as a user-visible 403.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_changing_fetches_carry_csrf_header() {
    let base = serve_once().await;
    // chat.js: chat completions + TTS test voice.
    let chat = reqwest::get(format!("{base}/static/chat.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // tts.js: two distinct playback call sites.
    let tts = reqwest::get(format!("{base}/static/tts.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for (name, body, needle) in [
        ("chat.js (chat completions)", &chat, "csrfHeaders()"),
        ("chat.js (TTS test voice)", &chat, "csrfHeaders()"),
        ("tts.js (first playback site)", &tts, "csrfHeaders()"),
        ("tts.js (second playback site)", &tts, "csrfHeaders()"),
    ] {
        assert!(
            body.contains(needle),
            "{name} is missing `{needle}`. The fetch() call to a protected route will be rejected by RequireAuth with 403 because no x-csrf-token header is sent. Spread the helper in the headers object: {{ 'Content-Type': 'application/json', ...window.nagentAuth?.csrfHeaders() }}."
        );
    }
    // Pin the helper itself so a future "simplification" that drops
    // it from auth.js surfaces here.
    let auth = reqwest::get(format!("{base}/static/auth.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        auth.contains("csrfHeaders"),
        "auth.js is missing the `csrfHeaders` helper. Protected POSTs have no way to read the per-session CSRF token."
    );
}
// The static handler now returns zero-copy bodies (rust-embed
// `Cow<'static, [u8]>`), a per-file `ETag` (SHA-256, 16 hex chars,
// weak), `If-None-Match` round-trip semantics, and a split
// `Cache-Control` policy (`no-cache` for first-party HTML/JS/CSS,
// `public, max-age=300` for `vendor/` placeholders until package I
// wires content-hashed vendor URLs).

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_party_assets_carry_etag_and_no_cache() {
    let base = serve_once().await;
    for path in ["/index.html", "/static/app.js", "/static/style.css"] {
        let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "{path} regressed");
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            etag.starts_with("W/\"") && etag.ends_with('"') && etag.len() == 20,
            "{path} ETag malformed (expected W/<16 hex>): {etag}"
        );
        let cc = resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            cc, "no-cache",
            "{path} first-party asset must use Cache-Control: no-cache (was {cc})"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn version_drift_inputs_are_consistent() {
    // The update banner compares the hash baked into the loaded
    // app.js against `/api/version`'s `frontend`. For that check to
    // fire exactly on a server rebuild (and not on every page load),
    // the three values the browser can observe must be the same
    // string: /api/version, /static/version.txt, and the constant
    // baked into /static/app.js by build.rs.
    let base = serve_once().await;

    let resp = reqwest::get(format!("{base}/api/version")).await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let info: serde_json::Value = resp.json().await.unwrap();
    let frontend = info["frontend"]
        .as_str()
        .expect("frontend field")
        .to_string();
    assert_eq!(frontend.len(), 16, "frontend hash shape: {frontend}");

    let resp = reqwest::get(format!("{base}/static/version.txt"))
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let served_txt = resp.text().await.unwrap().trim().to_string();
    assert_eq!(
        served_txt, frontend,
        "/static/version.txt must match /api/version.frontend"
    );

    let resp = reqwest::get(format!("{base}/static/app.js")).await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let app_js = resp.text().await.unwrap();
    let baked = format!("const __nagentSelfFrontendVersion = \"{frontend}\";");
    assert!(
        app_js.contains(&baked),
        "served app.js must carry the same hash baked in (expected `{baked}`)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vendor_assets_carry_short_max_age_placeholder() {
    let base = serve_once().await;
    for path in [
        "/static/vendor/ort/ort.min.js",
        "/static/vendor/marked/marked.min.js",
        "/static/vendor/katex/katex.min.css",
    ] {
        let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let cc = resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            cc, "public, max-age=300",
            "{path} vendor asset must use the short max-age cache (was {cc})"
        );
        // Vendor files still get an ETag so the browser will revalidate
        // before the 300 s window expires.
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            etag.starts_with("W/\"") && etag.len() == 20,
            "{path} vendor ETag malformed: {etag}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn if_none_match_round_trips_to_304() {
    let base = serve_once().await;
    // Plan R8a: the second response must be `304 Not Modified` and
    // must NOT carry a body, so the browser uses its cached copy
    // verbatim.
    let first = reqwest::get(format!("{base}/static/app.js")).await.unwrap();
    let etag = first
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let second = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .header(reqwest::header::IF_NONE_MATCH, etag.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(
        second.status(),
        reqwest::StatusCode::NOT_MODIFIED,
        "If-None-Match with the right ETag must yield 304 (was {}); ETag was {etag}",
        second.status(),
    );
    // Capture the ETag echo BEFORE consuming the body — `bytes()`
    // takes `self` and would move the response.
    let echo = second
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = second.bytes().await.unwrap();
    assert!(
        body.is_empty(),
        "304 must not carry a body (was {} bytes)",
        body.len()
    );
    // The 304 still carries the ETag so the client knows which
    // version it now holds.
    assert_eq!(echo, etag, "304 must echo the matched ETag");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn if_none_match_with_wrong_tag_returns_200_with_body() {
    let base = serve_once().await;
    let resp = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .header(reqwest::header::IF_NONE_MATCH, "W/\"deadbeefdeadbeef\"")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body = resp.bytes().await.unwrap();
    assert!(
        !body.is_empty(),
        "non-matching ETag must return the full body"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn if_none_match_with_wildcard_returns_304_for_existing_assets() {
    // RFC 9110 §13.1.2: `If-None-Match: *` matches any current
    // representation. The server must answer 304 when the asset
    // exists (even if the client has never seen the body), and
    // 404 when it does not.
    let base = serve_once().await;
    let resp = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_MODIFIED);
    let resp = reqwest::Client::new()
        .get(format!("{base}/static/does-not-exist.js"))
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_first_party_asset_referenced_by_index_html_is_served() {
    // Regression guard for the `shortcut-project-picker.js` bug: a
    // `<script src="/static/…">` tag in index.html whose file was
    // renamed/removed served a 404 with `Content-Type: text/plain`;
    // with `X-Content-Type-Options: nosniff` the browser then refused
    // to execute it ("blocked because of incorrect MIME type"), and
    // the console error was the only symptom. This test extracts every
    // first-party (non-vendor) `/static/*.js` / `.css` reference from
    // the served index.html and asserts each one returns 200 with a
    // JavaScript / CSS MIME type, so a dangling reference fails CI
    // instead of the user's browser.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // Collect `src="/static/…"` and `href="/static/…"` values, skip
    // the vendored bundles (they are asserted separately above and
    // are third-party, not first-party).
    let mut refs: Vec<String> = Vec::new();
    for attr in ["src=\"/static/", "href=\"/static/"] {
        let mut rest = &html[..];
        while let Some(pos) = rest.find(attr) {
            let after = &rest[pos + attr.len()..];
            let end = after.find('"').expect("unterminated attribute");
            let path = &after[..end];
            if !path.starts_with("vendor/") {
                refs.push(path.to_string());
            }
            rest = after;
        }
    }
    assert!(
        !refs.is_empty(),
        "no first-party /static/ references found in index.html — the extraction broke"
    );

    for path in refs {
        let url = format!("{base}/static/{path}");
        let resp = reqwest::get(&url).await.unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "index.html references /static/{path} but the server answered {} — a \
             missing asset is served as text/plain and the browser blocks it \
             under nosniff (the shortcut-project-picker.js bug)",
            resp.status(),
        );
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        if path.ends_with(".js") || path.ends_with(".mjs") {
            assert!(
                ctype.starts_with("application/javascript") || ctype.starts_with("text/javascript"),
                "/static/{path} served with Content-Type `{ctype}`; browsers refuse \
                 to execute a script whose MIME is not a JavaScript type"
            );
        } else if path.ends_with(".css") {
            assert!(
                ctype.starts_with("text/css"),
                "/static/{path} served with Content-Type `{ctype}`; expected text/css"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_export_menu_handler_matches_buttons_not_only_anchors() {
    // Regression guard for "clicking Export ▾ → Markdown/JSON/HTML does
    // nothing": the menu items are `<button data-format>` elements but
    // the click handler used to match only `a[data-format]`, so
    // `closest()` never found a target and the handler returned early.
    // The handler must match any `[data-format]` element.
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/chat.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("closest(\"[data-format]\")"),
        "chat.js export-menu click handler no longer matches `[data-format]` — the \
         menu items are `<button data-format>`, so an `a[data-format]`-only \
         selector silently drops every click and the export menu does nothing."
    );
    assert!(
        body.contains("runSessionExport(activeSessionId(), target.dataset.format)"),
        "chat.js export-menu click handler no longer forwards the format to \
         runSessionExport — the export menu is wired but inert."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_custom_components_are_kebab_and_explicitly_closed() {
    // Regression: Vue components in an in-DOM template must be
    // kebab-case and explicitly closed. The HTML parser lowercases tag
    // names, so `<PageHeader>` becomes `pageheader`, which Vue cannot
    // resolve to the registered `PageHeader` (its `#actions` slot then
    // renders nothing — that hid the "+ New blueprint" button); and a
    // self-closing `<field ... />` is parsed as an open tag, swallowing
    // the following siblings (`#chat-temperature` never rendered).
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        !html.contains("<PageHeader")
            && !html.contains("<StatusPill")
            && !html.contains("<Markdown")
            && !html.contains("<Field"),
        "index.html uses PascalCase component tags — the HTML parser lowercases them and Vue cannot resolve them in an in-DOM template"
    );
    for tag in ["page-header", "status-pill", "markdown", "field"] {
        // `<tag ` / `<tag>` so native look-alikes (`<fieldset`) don't count.
        let opens =
            html.matches(&format!("<{tag} ")).count() + html.matches(&format!("<{tag}>")).count();
        let closes = html.matches(&format!("</{tag}>")).count();
        assert!(
            opens > 0 && opens == closes,
            "index.html has {opens} `<{tag}` tags but {closes} `</{tag}>` closers — a self-closing custom component is parsed as an open tag in an in-DOM template and hides the following siblings from the DOM."
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_wire_once_guards_survive_shell_reclones() {
    // Regression: the wire-once guards for the chat form, the New-chat
    // button and the location controls were module-level `let` flags.
    // Template module scripts evaluate only once per page load, so
    // after a shell re-clone (logout/login) the flags stayed true and
    // the fresh elements were never re-wired — New chat went dead while
    // document-level listeners (guarded on window) kept working. The
    // guard must key on the element itself — now via the wired.js
    // WeakSet helper (isWired/markWired) instead of `__nagent*` expandos.
    let base = serve_once().await;
    // 6c-2 split: the form guard stays in chat.js, the sidebar guard
    // moved to chat/sessions.js, the location guard to chat/location.js.
    let mut js = reqwest::get(format!("{base}/static/chat.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for path in ["/static/chat/sessions.js", "/static/chat/location.js"] {
        let extra = reqwest::get(format!("{base}{path}"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        js.push('\n');
        js.push_str(&extra);
    }

    for flag in [
        "let _formWired",
        "let _chatSidebarWired",
        "let _locationWired",
    ] {
        assert!(
            !js.contains(flag),
            "chat modules still declare the module-level guard `{flag}` — module scripts run once per page load, so the flag blocks re-wiring after a shell re-clone. Guard per-element via wired.js instead."
        );
    }
    for guard in ["isWired(form)", "isWired(btn)", "isWired(pill)"] {
        assert!(
            js.contains(guard),
            "chat modules are missing the per-element wire-once guard `{guard}` (wired.js) — without it the wire-once functions cannot tell a fresh (re-cloned) element from an already-wired one."
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn router_js_served_and_wires_hashchange() {
    // router.js is the hash-routing layer: it must be served as a real
    // JS module asset (the generic first-party-refs test covers the
    // 200/MIME part for every referenced file; here we guard the wiring
    // substrings so a refactor that drops the hashchange listener —
    // and with it every shareable URL — fails CI).
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/router.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("addEventListener(\"hashchange\""),
        "router.js no longer listens for `hashchange` — pasting `#/prs` in a new tab would not switch the view."
    );
    assert!(
        body.contains("applyFromHash") && body.contains("dispatchRoute"),
        "router.js lost the deep-link apply path (applyFromHash/dispatchRoute). A hard load on `#/prs` would land on the stored mode instead."
    );
    assert!(
        body.contains("mode === \"settings\""),
        "router.js no longer special-cases the `#/settings/<section>` route — deep links into a settings section would break."
    );
    assert!(
        body.contains("mode === \"discussion\""),
        "router.js no longer maps `#/discussion/<session-id>` — refreshing a chat would lose the session deep link."
    );
    assert!(
        body.contains("subtab: parts[2] || \"\"")
            && body.contains("\"/\" + section + \"/\" + subtab"),
        "router.js lost the settings sub-tab hash segment (`#/settings/<section>/<subtab>`) — settings sub-tabs would no longer be deep-linkable or survive a reload."
    );
    assert!(
        body.contains("go(mode, section, subtab)"),
        "router.js `router.go` no longer accepts the sub-tab argument — tabbed settings components could not write the active sub-tab into the hash."
    );
    assert!(
        body.contains("export const router") && body.contains("export function onRoute"),
        "router.js no longer exports the router API (router/onRoute) — mode.js could not subscribe to route changes and links would stop being shareable."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_carries_welcome_view_and_routing_scripts_in_order() {
    // The welcome view, its sidebar tab and the three new script tags
    // must be present; router.js must be referenced BEFORE mode.js so
    // the deep-link pending route is registered before mode.js's boot
    // would mirror the stored mode into the hash.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for marker in [
        "<main id=\"view-welcome\"",
        "id=\"mode-welcome-btn\"",
        "data-mode=\"welcome\"",
        "id=\"welcome-widgets\"",
        "src=\"/static/router.js\"",
        "src=\"/static/mode.js\"",
        "src=\"/static/welcome-view.js\"",
        "src=\"/static/welcome.js\"",
    ] {
        assert!(
            html.contains(marker),
            "index.html is missing `{marker}` — the welcome view / hash router is not wired into the shell."
        );
    }
    let router_pos = html.find("src=\"/static/router.js\"").unwrap();
    let mode_pos = html.find("src=\"/static/mode.js\"").unwrap();
    assert!(
        router_pos < mode_pos,
        "router.js must be included before mode.js (pos {router_pos} vs {mode_pos}) so the pending deep link exists before mode.js mirrors the stored mode into location.hash."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mode_js_defaults_to_welcome_and_mirrors_hash() {
    // mode.js owns the mode table and the hash sync. Guards: the
    // welcome mode is the default (fresh profiles land on it), the
    // hash mirror exists (replaceState, no hashchange loop), and the
    // dashboardflags event lets the welcome widgets re-gate themselves
    // when an integration toggles `show_dashboard`.
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/mode.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("DEFAULT_MODE = \"welcome\""),
        "mode.js no longer defaults to the welcome mode — fresh profiles would not land on the welcome panel."
    );
    assert!(
        body.contains("\"welcome\"")
            && body.contains("mode-welcome-btn")
            && body.contains("view-welcome"),
        "mode.js lost the welcome entry in VALID_MODES/PAIRS — the Welcome tab cannot be activated."
    );
    assert!(
        body.contains("function syncHashFromDom(") && body.contains("history.replaceState"),
        "mode.js no longer mirrors the active mode into location.hash — URLs would stop reflecting (and sharing) the visible view."
    );
    assert!(
        body.contains("resyncHash") && body.contains("function show("),
        "mode.js no longer exports show/resyncHash — the router could not apply deep links."
    );
    assert!(
        body.contains("nagent:session-switch"),
        "mode.js no longer dispatches `nagent:session-switch` for `#/discussion/<session-id>` — a refreshed deep link would not select the session."
    );
    assert!(
        body.contains("dashboardflags"),
        "mode.js no longer dispatches `dashboardflags` — the welcome widgets would not refresh when a dashboard tab is enabled/disabled."
    );
    assert!(
        body.contains("nagent.settings.subtab") && body.contains("function showSettingsSubtab("),
        "mode.js lost the settings sub-tab persistence and hash sync — `#/settings/<section>/<subtab>` links would no longer restore the sub-tab on reload."
    );
    assert!(
        body.contains("detail: { section: target, subtab: activeSubtab }"),
        "mode.js no longer publishes the active sub-tab in the `settingssectionchange` detail — tabbed settings components could not restore their tab from the hash."
    );
    assert!(
        body.contains("lastDispatched"),
        "mode.js no longer tracks the dispatched hash route — boot/rebind would overwrite a deep-linked mode/section/sub-tab with the stored values."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tabbed_settings_components_sync_subtab_with_hash() {
    // The two tabbed settings sections (memory, audit) must keep their
    // sub-tab in the URL hash: both derive the initial tab from
    // `parseHash()` and both write the tab back through
    // `mode.showSettingsSubtab`, so a reload or a shared link lands on
    // the same tab.
    let base = serve_once().await;
    let memory = reqwest::get(format!("{base}/static/settings-memory.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        memory.contains("parseHash") && memory.contains("mode.showSettingsSubtab(tab)"),
        "settings-memory.js no longer syncs the personal/projects sub-tab with the hash — `#/settings/memory/projects` links would lose the tab on reload."
    );
    assert!(
        memory.contains("detail.section !== \"memory\"") && memory.contains("detail.subtab"),
        "settings-memory.js no longer reacts to `settingssectionchange` with the sub-tab detail — the memory tab could not be restored from the hash."
    );
    let audit = reqwest::get(format!("{base}/static/settings-audit.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        audit.contains("initialAuditTab") && audit.contains("AUDIT_TABS"),
        "settings-audit.js no longer derives its initial tab from the hash sub-tab — `#/settings/audit/runs` links would land on the overview tab."
    );
    assert!(
        audit.contains("mode.showSettingsSubtab(tab)"),
        "settings-audit.js no longer writes the active tab into the hash — audit sub-tabs would be lost on reload."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn welcome_js_fetches_pr_and_story_counts_with_limit_1() {
    // The welcome widgets read the PR/story counts from the pure-API
    // list endpoints with `limit=1`: the server computes `total`
    // before truncating (nagent-github client.rs) / passes through the
    // Shortcut search `total`, so one cheap cached call yields the real
    // count. Guards pin both endpoints and the `welcomeView` export.
    let base = serve_once().await;
    let body = reqwest::get(format!("{base}/static/welcome.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("/api/integrations/github/prs") && body.contains("state=open&limit=1"),
        "welcome.js no longer fetches the open-PR count via `/api/integrations/github/prs?state=open&limit=1` — the PR widget would have no data source."
    );
    assert!(
        body.contains("body?.data ?? body"),
        "welcome.js no longer unwraps the `{{ data: … }}` envelope on the PR list response — `GET /api/integrations/github/prs` returns `{{ data: {{ total, count, prs, … }} }}`, so reading `body.total` directly is undefined and the widget would always show 0."
    );
    assert!(
        body.contains("/api/integrations/shortcut/stories") && body.contains("limit=1"),
        "welcome.js no longer fetches the story count via `/api/integrations/shortcut/stories?limit=1` — the stories widget would have no data source."
    );
    assert!(
        body.contains("welcomeView")
            && body.contains("prsEnabled")
            && body.contains("storiesEnabled"),
        "welcome.js lost the Vue view import or the show_dashboard gating — widgets would render even when the PRs/Stories tabs are disabled."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn welcome_view_and_css_carry_widget_contract() {
    // welcome-view.js mounts the widget grid and pushes state through the
    // `welcomeView` export; style.css must carry the card BEM classes plus
    // the mobile single-column collapse inside the 720px media query.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/welcome-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("export const welcomeView")
            && js.contains("#welcome-widgets")
            && js.contains("nagent:welcome-view-ready"),
        "welcome-view.js lost the view export, the mount point or the ready event — welcome.js could not push widget state into the grid."
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for cls in [
        ".welcome-grid",
        ".welcome-card",
        ".welcome-card-count",
        ".welcome-card--error",
    ] {
        assert!(
            css.contains(cls),
            "style.css no longer defines `{cls}` — the welcome widgets render unstyled."
        );
    }
    // rfind: an unrelated 720px media query exists earlier in the file;
    // the welcome collapse block is appended at the end.
    let media_pos = css
        .rfind("@media (max-width: 720px)")
        .expect("style.css is missing the 720px media query");
    let block = &css[media_pos..media_pos + 400.min(css.len() - media_pos)];
    assert!(
        block.contains(".welcome-grid") && block.contains("grid-template-columns: 1fr"),
        "the 720px media query no longer collapses .welcome-grid to a single column — mobile users get a horizontally cramped widget grid."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_settings_live_in_one_drawer_not_a_duplicated_bar() {
    // The Discussion view used to print the speech language,
    // translate-to-English and read-aloud controls twice: once in a
    // permanent `.chat-audio` bar above the conversation and once inside
    // the `Advanced` disclosure. The second copy was unreachable behind a
    // `<summary>` and both ate vertical space the transcript needed.
    //
    // The contract now: exactly one instance of each control, all of
    // them inside `#chat-sheet` (the right-hand drawer opened by
    // `#chat-settings-btn`). A duplicated id would make
    // `getElementById` resolve to the first copy while the visible one
    // is the second — the classic "the picker does nothing" bug.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let sheet_open = html
        .find("id=\"chat-sheet\"")
        .expect("index.html lost the #chat-sheet drawer shell");
    // The speech controls are the last block of `#chat-sheet`, so the
    // slice runs to the message list that follows the drawer.
    let sheet_close = html[sheet_open..]
        .find("id=\"chat-messages\"")
        .map(|p| sheet_open + p)
        .expect("the #chat-messages list must follow the drawers");
    let sheet = &html[sheet_open..sheet_close];

    for id in [
        "chat-lang-select",
        "chat-translate-check",
        "chat-tts-check",
        "chat-tts-voice-en",
        "chat-tts-voice-fr",
        "chat-tts-speed",
        "chat-tts-autoplay",
        "chat-tts-stop-on-send",
        "chat-tts-test",
    ] {
        let needle = format!("id=\"{id}\"");
        assert_eq!(
            html.matches(&needle).count(),
            1,
            "`{id}` must appear exactly once in index.html — a duplicate makes \
             `getElementById` resolve to the hidden copy and the visible control \
             stops working"
        );
        assert!(
            sheet.contains(&needle),
            "`{id}` must live inside the #chat-sheet drawer"
        );
    }

    // The trigger and the close affordances the controller binds to.
    for id in [
        "chat-settings-btn",
        "chat-sheet-scrim",
        "chat-sheet-panel",
        "chat-sheet-close",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html is missing `{id}` — chat-settings-sheet.js binds it by id"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_pill_auto_expands_while_live_and_collapses_on_settle() {
    // The pill used to stay collapsed at all times, so streamed
    // thinking was invisible unless the user happened to notice the
    // summary row. It now opens on the first
    // live reasoning delta and collapses again when the answer starts
    // ("Thought for 9s") — unless the user enabled "keep the thinking
    // trace expanded" in Chat settings. The labels and the duration
    // round trip are unchanged.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/chat/reasoning.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        js.contains("chat-message__reasoning") && js.contains("rz__label"),
        "chat/reasoning.js lost the pill markup — the live and settled traces \
         would render with two different DOM shapes and jump at stream end"
    );
    assert!(
        js.contains("\"Thinking…\"") && js.contains("Thought for "),
        "chat/reasoning.js must keep both labels: the live one and the settled \
         \"Thought for <duration>\" one"
    );
    assert!(
        js.contains("details.open = false"),
        "the reasoning pill must still start collapsed — expanding before the \
         first delta arrives would flash an empty trace"
    );
    assert!(
        js.contains("details.open = true"),
        "the live pill must auto-expand on the first reasoning delta — a \
         collapsed one hides the thinking entirely"
    );
    assert!(
        js.contains("expandReasoningByDefault"),
        "the collapse-on-settle must respect the keep-expanded preference"
    );
    assert!(
        js.contains("userToggled"),
        "the live pill must re-open on every new reasoning delta unless the \
         user collapsed it by hand — tool rounds force-collapse the pill, and \
         a one-shot auto-expand leaves the rest of the turn invisible"
    );

    // The streaming island has to keep the duration in the in-memory
    // session cache, otherwise switching sessions loses the
    // "Thought for 9s" label mid-page.
    let stream = reqwest::get(format!("{base}/static/chat/stream.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        stream.contains("reasoningMs"),
        "chat/stream.js no longer keeps `reasoningMs` with the trace — the \
         duration disappears from the pill when the session is reloaded \
         in-page"
    );
    assert!(
        stream.contains("chat-message-stopped-note"),
        "the AbortError path must keep the bubble's children (reasoning \
         pill + tool trace) and append a stopped note — wiping the bubble \
         with textContent leaves a cancelled turn without its trace"
    );
    // The server is the source of truth: the
    // browser no longer pushes messages or stores chat state in
    // localStorage, and the server never persisted a reasoning duration
    // (the old `reasoning_ms` POST field had no column), so the sync
    // layer must map the fields the server actually stores instead.
    let sync = reqwest::get(format!("{base}/static/chat/server-sync.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        sync.contains("r.reasoning"),
        "chat/server-sync.js no longer maps the server-stored `reasoning` \
         field when loading a session's messages"
    );
    let sessions = reqwest::get(format!("{base}/static/chat-sessions.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !sessions.contains("nagent.chat.sessions")
            && !sessions.contains("nagent.chat.history")
            && !sessions.contains("nagent.chat.active"),
        "chat-sessions.js still persists chat sessions/history/active id \
         in localStorage — they are server-side now (only the model picker \
         pref may stay local)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_submenu_feeds_the_request_body() {
    // Plan 1797532119304 §4.8 (operator decision): the composer's
    // separate `#chat-reasoning` select is gone — the per-model
    // reasoning submenu inside the model dropdown owns the level
    // choice, `chat/stream.js` reads the per-model preference and
    // sends it as `reasoning.level` on every turn.
    let base = serve_once().await;
    let composer = reqwest::get(format!("{base}/static/chat-composer-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !composer.contains("chat-reasoning"),
        "chat-composer-view.js grew the `#chat-reasoning` select back — \
         the reasoning level is owned by the model dropdown's per-model \
         submenu (plan §4.8), not by a separate composer control"
    );
    let combo = reqwest::get(format!("{base}/static/chat-model-combo.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        combo.contains("setReasoningLevelFor") && combo.contains("chat-model-levels"),
        "chat-model-combo.js lost the per-model reasoning submenu — the \
         level choice must stay reachable from the model dropdown"
    );
    let stream = reqwest::get(format!("{base}/static/chat/stream.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        stream.contains("body.reasoning") && stream.contains("getReasoningLevelFor"),
        "chat/stream.js no longer sends the per-model reasoning level as \
         `reasoning.level` — the provider knob would silently stop working"
    );
    let prefs = reqwest::get(format!("{base}/static/chat/reasoning-prefs.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        prefs.contains("nagent.chat.reasoningLevel")
            && prefs.contains("nagent.chat.reasoningExpand")
            && prefs.contains("setReasoningLevelFor"),
        "chat/reasoning-prefs.js lost the preference keys or the \
         per-model level setter"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blueprint_model_combo_shares_the_reasoning_submenu() {
    // Operator directive 2026-12-17: ONE model selector component for
    // chat and blueprints — the chat implementation is the reference.
    // The blueprint inspector wires the same ModelCombo with the
    // reasoning level as a controlled prop (node cfg `reasoning_level`)
    // instead of the chat's per-model localStorage preference.
    let base = serve_once().await;
    let view = reqwest::get(format!("{base}/static/blueprint-editor-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        view.contains("reasoning-levels") && view.contains("reasoning-change"),
        "blueprint-editor-view.js must wire the shared ModelCombo's \
         controlled reasoning mode (reasoning-levels prop + \
         reasoning-change emit) — the blueprint selector diverging from \
         the chat selector is the bug this guard prevents"
    );
    let editor = reqwest::get(format!("{base}/static/blueprint-editor.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        editor.contains("reasoning_level"),
        "blueprint-editor.js must carry the node's reasoning_level cfg \
         into the model field — the level has to persist with the node"
    );
    let combo = reqwest::get(format!("{base}/static/chat-model-combo.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        combo.contains("reasoningLevels") && combo.contains("reasoning-change"),
        "chat-model-combo.js must keep the controlled reasoning mode \
         (reasoningLevels prop + reasoning-change emit) alongside the \
         chat's preference-backed mode"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temperature_locked_error_surfaces_a_typed_card() {
    // Plan 1797532119304 §4.4: the Mistral 3051 (temperature locked by
    // reasoning_effort) 400 is typed server-side as
    // `temperature_controlled_by_reasoning`; the chat UI must key off
    // that type and render the actionable card instead of raw JSON.
    let base = serve_once().await;
    let render = reqwest::get(format!("{base}/static/chat/render.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        render.contains("temperature_controlled_by_reasoning")
            && render.contains("renderTemperatureLockedIfApplicable"),
        "chat/render.js lost the temperature-locked error card — a 3051 \
         upstream reply would surface as raw JSON again"
    );
    let stream = reqwest::get(format!("{base}/static/chat/stream.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        stream.contains("renderTemperatureLockedIfApplicable"),
        "chat/stream.js no longer routes the typed temperature-locked \
         error to its card handler"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn combo_rehosted_select_never_paints_a_second_dropdown() {
    // Regression guard for the "two language pickers" bug in the chat
    // settings drawer. `mountCombo` (vue-components.js) re-hosts the
    // `<select>` inside a `.combo` span and sets `hidden` on it: the
    // combo button is the visible control and the select is only the
    // value holder. An author rule that gives the re-hosted select a
    // `display` (or lets a width/padding make it paint) puts a second,
    // native dropdown underneath the combo, which is what the drawer
    // did.
    //
    // The contract: the drawer's field styles the combo, and it
    // explicitly keeps a `[hidden]` select out of the layout.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        css.contains(".drawer__field select[hidden]"),
        "style.css lost the `.drawer__field select[hidden]` guard. \
         `mountCombo` hides the native select it re-hosts, and without this \
         rule the drawer paints both the combo button and the raw select — \
         the duplicate language dropdown."
    );
    assert!(
        css.contains(".drawer__field .combo"),
        "style.css no longer sizes/thins the `.combo` wrapper inside a drawer \
         field, so the combo button and the label stop sharing one column."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_header_keeps_status_and_icon_buttons_and_drops_clear() {
    // The Discussion header is sticky and holds exactly: the model/status
    // pill and two equal icon buttons (export, settings). The Clear
    // button moved to the sidebar session row, so it must not come back —
    // a second destructive affordance in the header duplicates the
    // session list's own action and is far from the session it deletes.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let header_start = html
        .find("<header class=\"chat-header\">")
        .expect("index.html lost the Discussion header");
    let header_end = html[header_start..]
        .find("</header>")
        .map(|p| header_start + p)
        .expect("the Discussion header is never closed");
    let header = &html[header_start..header_end];

    assert!(
        !header.contains("id=\"chat-clear\""),
        "the Clear button is back in the Discussion header — clearing is a \
         per-session action and belongs on the sidebar session row"
    );
    for id in [
        "chat-status",
        "chat-export-menu",
        "chat-settings-btn",
        "chat-docs-btn",
    ] {
        assert!(
            header.contains(&format!("id=\"{id}\"")),
            "the Discussion header lost `{id}`"
        );
    }
    for id in ["chat-env-btn", "chat-activity-btn"] {
        assert!(
            !header.contains(&format!("id=\"{id}\"")),
            "the Discussion header regained `{id}` — environment moved to \
             Settings → Integrations and activity to the Reminders sidebar view"
        );
    }
    // Both buttons must share one chrome so the row reads as equal
    // controls rather than a text button next to an icon.
    // Every header control must share one chrome so the row reads as a
    // quiet cluster rather than a text button next to a row of icons.
    assert!(
        header.contains("chat-icon-menu") && header.matches("chat-icon-btn").count() >= 4,
        "the header's export menu, documents and settings triggers no longer \
         share the `.chat-icon-btn` chrome"
    );

    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let header_rule = css
        .find(".chat-header {")
        .expect("style.css lost the .chat-header rule");
    let rule = &css[header_rule..header_rule + 700.min(css.len() - header_rule)];
    assert!(
        rule.contains("position: sticky"),
        ".chat-header is no longer sticky — the LLM status pill and the \
         settings button scroll away from the bottom of a long answer"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_and_settings_icon_buttons_share_one_box_model() {
    // The export menu is a `<details>` whose `<summary>` carries
    // `.chat-icon-btn`. A `<summary>` defaults to `display: list-item`,
    // so it ignored the flex centring the class sets and kept the
    // `list-item` box — the export button then read as a squarer, off-
    // centre button next to the settings one. Both must declare the
    // same inline-flex box.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let rule_at = css
        .find(".chat-icon-menu > summary {")
        .expect("style.css lost the `.chat-icon-menu > summary` rule");
    let rule = &css[rule_at..rule_at + 320.min(css.len() - rule_at)];
    assert!(
        rule.contains("display: inline-flex")
            && rule.contains("align-items: center")
            && rule.contains("justify-content: center"),
        "the export menu's `<summary>` no longer re-declares the flex box. \
         A `<summary>` defaults to `display: list-item`, which ignores the \
         `.chat-icon-btn` centring and gives the export button a different \
         shape from the settings button beside it."
    );
    // `::marker` is the standard hook; the WebKit pseudo-element alone
    // leaves the triangle in Firefox once `display` is not `list-item`.
    assert!(
        css.contains(".chat-icon-menu > summary::marker"),
        "the disclosure marker is no longer reset on the export summary"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn documents_live_in_header_drawer() {
    // The documents panel used to occupy the Discussion view permanently:
    // a left rail that cost 260px on every screen. It is now a right-hand
    // drawer opened from a small header button before the export menu, so
    // the conversation owns the full width. The environment and activity
    // drawers left the chat header (integrations live in Settings →
    // Integrations, reminders and timers in the Reminders sidebar view),
    // so their ids must stay out of the markup.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    for id in ["chat-docs", "chat-docs-panel", "chat-docs-btn"] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html is missing `{id}` — chat-settings-sheet.js binds it by id"
        );
    }
    for id in [
        "chat-env",
        "chat-env-panel",
        "chat-env-btn",
        "chat-activity",
        "chat-activity-panel",
        "chat-activity-btn",
        "chat-integrations",
    ] {
        assert!(
            !html.contains(&format!("id=\"{id}\"")),
            "index.html regained `{id}` — the environment/activity chat \
             drawers were removed (Settings → Integrations, Reminders view)"
        );
    }

    // No rail any more: the drawer is absolutely positioned over the
    // view, so a surviving `.chat-sidebar` would push the conversation.
    assert!(
        !html.contains("chat-sidebar"),
        "the documents rail markup is back in index.html — the panel now \
         lives in the `#chat-docs` drawer"
    );

    // Header order: documents, then export and settings.
    let header_start = html
        .find("<header class=\"chat-header\">")
        .expect("index.html lost the Discussion header");
    let header = &html[header_start..];
    let docs_at = header.find("id=\"chat-docs-btn\"").unwrap();
    let export_at = header.find("id=\"chat-export-menu\"").unwrap();
    assert!(
        docs_at < export_at && export_at < header.find("id=\"chat-settings-btn\"").unwrap(),
        "the documents button must sit between the status pill and the \
         export/settings pair"
    );

    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains(".drawer__panel--narrow"),
        "style.css lost the narrow drawer variant the documents `#chat-docs` \
         panel declares"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reminders_live_in_their_own_sidebar_view() {
    // Reminders & timers moved out of the chat header's activity drawer
    // and out of the Tasks view into their own top-level view, reached
    // from the left sidebar's Tasks submenu, before Blueprints.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    for id in [
        "view-reminders",
        "mode-reminders-btn",
        "reminders-list",
        "reminders-refresh",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html is missing `{id}` — the Reminders view binds it"
        );
    }

    // The entry sits in the Tasks submenu, before the Blueprints entry.
    let subnav_at = html.find("id=\"sidebar-tasks-sub\"").unwrap();
    let reminders_at = html.find("id=\"mode-reminders-btn\"").unwrap();
    let blueprints_at = html.find("id=\"mode-blueprints-btn\"").unwrap();
    assert!(
        subnav_at < reminders_at && reminders_at < blueprints_at,
        "the Reminders entry must sit inside the Tasks submenu, before Blueprints"
    );

    // The Tasks view no longer carries the reminders list.
    let tasks_start = html
        .find("<main id=\"view-tasks\"")
        .expect("index.html lost the Tasks view");
    let tasks_end = html[tasks_start..]
        .find("</main>")
        .map(|p| tasks_start + p)
        .expect("the Tasks view is never closed");
    let tasks = &html[tasks_start..tasks_end];
    assert!(
        !tasks.contains("reminders-list"),
        "the reminders list is back inside the Tasks view — it moved to \
         its own sidebar view"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_bubble_right_aligned_with_offset_from_edge() {
    // `.chat-messages > *` centres every turn on the reading column.
    // The user's bubble is the one element that must not be centred: it
    // is the only right-aligned voice. `margin-right: auto` would
    // re-balance the centring margin and leave it dead centre. A fixed
    // `margin-right` offset keeps it right-aligned while leaving visual
    // breathing room against the edge of the reading column.
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let rule_at = css
        .find(".chat-messages > .chat-user {")
        .expect("style.css lost the `.chat-messages > .chat-user` override");
    let rule = &css[rule_at..rule_at + 300.min(css.len() - rule_at)];
    assert!(
        rule.contains("margin-left: auto") && rule.contains("margin-right: 5rem"),
        "the user bubble lost its right-edge offset. \
         `margin-right: auto` re-centres it against the `margin-inline: auto` \
         every turn inherits, leaving the user's turn dead centre instead of \
         on the right."
    );
    assert!(
        !rule.contains("margin-right: auto"),
        "the user bubble must not use `margin-right: auto` — it re-centres \
         the bubble instead of keeping it right-aligned."
    );
    assert!(
        rule.contains("width: fit-content"),
        "the user bubble lost `width: fit-content` — a short reply would \
         stretch across the whole column"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn i18n_keys_used_in_index_html_exist_in_dictionaries() {
    // `static/i18n.js` resolves `data-i18n*` attributes in index.html
    // against `static/i18n/<lang>.json`, falling back to en.json for
    // missing keys. A key referenced in the markup but absent from
    // en.json renders as the raw key id — this test fails instead.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let mut keys = std::collections::BTreeSet::new();
    let mut rest = html.as_str();
    while let Some(at) = rest.find("data-i18n") {
        let after = &rest[at..];
        let Some(q) = after.find('"') else { break };
        let after_q = &after[q + 1..];
        let Some(end) = after_q.find('"') else { break };
        let attr = after[..q].trim_end_matches('=');
        if attr == "data-i18n"
            || attr == "data-i18n-aria"
            || attr == "data-i18n-title"
            || attr == "data-i18n-placeholder"
        {
            keys.insert(after_q[..end].to_string());
        }
        rest = &after_q[end + 1..];
    }
    assert!(
        keys.len() > 20,
        "expected the app shell chrome to carry data-i18n attributes, found {}",
        keys.len()
    );

    for lang in ["en", "fr"] {
        let resp = reqwest::get(format!("{base}/static/i18n/{lang}.json"))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "/static/i18n/{lang}.json must be served"
        );
        let dict: serde_json::Value = resp.json().await.unwrap();
        let obj = dict.as_object().expect("dictionary must be a JSON object");
        for key in &keys {
            assert!(
                obj.contains_key(key.as_str()),
                "index.html references `{key}` but /static/i18n/{lang}.json does not define it"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn composer_queues_messages_instead_of_dropping_them() {
    // A message typed while a turn is in flight used to be lost: the
    // textarea was disabled AND the send button was `:hidden`, so the
    // user had no way to line up the next message. The queue band
    // above the composer (`chat/queue.js` + `#chat-outbox`) must stay
    // reachable in both states — a regression here silently stops the
    // user from queueing, which is indistinguishable from a dead UI.
    let base = serve_once().await;
    let composer = reqwest::get(format!("{base}/static/chat-composer-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        composer.contains("id=\"chat-outbox\""),
        "the composer lost its `#chat-outbox` band; queued messages become invisible"
    );
    assert!(
        composer.contains("enqueueMessage("),
        "the composer no longer routes a send to `enqueueMessage`; a message typed mid-turn is dropped on the floor"
    );
    assert!(
        !composer.contains(":disabled=\"streamingUi\""),
        "`#chat-input` is disabled again while streaming — the user cannot type the next message to queue it"
    );
    assert!(
        !composer.contains(
            "id=\"chat-send\" type=\"submit\" aria-label=\"Send message\" :hidden=\"streamingUi\""
        ),
        "`#chat-send` is hidden again while streaming — the only way left to submit a queued message is gone"
    );

    let queue = reqwest::get(format!("{base}/static/chat/queue.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        queue.contains("store.chat.paused"),
        "the queue drain no longer waits on a parked approval round; it would send over the round the user is still deciding"
    );
    assert!(
        queue.contains("chatRuntime.inflight"),
        "the queue drain no longer waits on the in-flight turn; messages would interleave with the active stream"
    );

    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains(".chat-outbox__item") && css.contains(".chat-outbox__drop"),
        "style.css lost the queue band rules; the band renders as an unstyled list"
    );
}

/// The Tasks view carries the webhook-binding and polling-monitor
/// sandboxes: the per-task buttons, the two
/// sandbox sections and the run-source badge copy. A refactor that drops
/// any of them leaves the autonomy triggers unreachable from the UI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_view_carries_webhook_and_monitor_sandboxes() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("@click=\"openWebhook(t)\"") && html.contains("@click=\"openMonitor(t)\""),
        "index.html lost the per-task Webhook / Monitor buttons; the autonomy triggers are unreachable from the UI"
    );
    assert!(
        html.contains("id=\"tasks-webhook-sandbox\"")
            && html.contains("id=\"tasks-monitor-sandbox\""),
        "index.html lost the webhook-binding / monitor sandbox sections"
    );
    assert!(
        html.contains("Started by a polling monitor"),
        "index.html run-source badge no longer explains the `poll` source"
    );

    let js = reqwest::get(format!("{base}/static/tasks-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for needle in [
        "async function saveWebhook()",
        "async function deleteBinding(",
        "async function saveMonitor()",
        "async function deleteMonitor(",
        "/api/webhook-bindings",
        "/api/monitors",
    ] {
        assert!(
            js.contains(needle),
            "tasks-view.js lost `{needle}`; the webhook/monitor sandbox no longer drives its API"
        );
    }
}

/// The chat carries the spec-first-loop UI:
/// the header button + popover, the `spec_stage` push branch (gate
/// notification + Plan-mode re-assert) and the specs module driving
/// `/api/specs*` with the human gate actions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_carries_the_spec_first_loop_ui() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"chat-specs-btn\"") && html.contains("id=\"chat-specs-pop\""),
        "index.html lost the specs header button / popover; the spec-first loop is unreachable from the chat"
    );
    assert!(
        html.contains("/static/chat/specs.js"),
        "index.html no longer loads the specs module"
    );

    let js = reqwest::get(format!("{base}/static/chat/specs.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for needle in [
        "/api/specs?session_id=",
        "/decide",
        "/document",
        "async function approveAndContinue(",
        "Approve & start implementation",
        "setPlanMode(true)",
    ] {
        assert!(
            js.contains(needle),
            "chat/specs.js lost `{needle}`; the spec gate no longer drives the loop"
        );
    }

    let activity = reqwest::get(format!("{base}/static/chat/activity.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        activity.contains("spec_stage") && activity.contains("handleSpecStage"),
        "chat/activity.js lost the `spec_stage` push branch; gates no longer notify or re-assert Plan mode"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_drawer_ci_button_requires_a_ci_available_run() {
    // The Check CI button is only meaningful for a finished run with
    // a sandbox attached (the server stamps `ci_available` on the run
    // detail); showing it on a live or sandbox-less run produced a
    // no-op click or a confusing 400.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"bp-run-ci\" class=\"bp-run-ci\" v-if=\"ci.available\""),
        "index.html must gate the Check CI block on `ci.available` — an always-visible button invites no-op clicks"
    );
    let view = reqwest::get(format!("{base}/static/blueprint-run-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        view.contains("setCiAvailable"),
        "blueprint-run-view.js must expose setCiAvailable so the run loader can gate the button"
    );
    let run = reqwest::get(format!("{base}/static/blueprint-run.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        run.contains("run.ci_available"),
        "blueprint-run.js must feed the server's ci_available flag into the view"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_llm_offers_the_subtask_model_preference() {
    // The per-user subtask model preference (tier 2 of the task_spawn
    // model ladder) is edited in Settings → LLM from the same model
    // catalog the chat picker uses, and persists through the
    // server-side preferences row.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("v-model=\"subtaskModel\""),
        "index.html must carry the Subtask model select in Settings → LLM"
    );
    let settings = reqwest::get(format!("{base}/static/settings-llm.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        settings.contains("subtaskModel") && settings.contains("llm_model_groups"),
        "settings-llm.js must bind the subtask model select to the shared model catalog"
    );
    let prefs = reqwest::get(format!("{base}/static/preferences.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        prefs.contains("subtask_model"),
        "preferences.js must round-trip the subtask_model preference to the server"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_result_never_dumps_raw_inputs_when_output_nodes_exist() {
    // An empty output node used to trigger a fallback that listed every
    // node's raw output with its name as the label — the user read the
    // input dumps as the model's answer. The raw dump is now only for
    // blueprints that declare no output.text node at all.
    let base = serve_once().await;
    let run = reqwest::get(format!("{base}/static/blueprint-run.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        run.contains("parts.length === 0 && outs.length === 0"),
        "blueprint-run.js must only fall back to the raw per-node dump when the blueprint declares no output.text node"
    );
    assert!(
        run.contains("The output node(s) produced no text"),
        "blueprint-run.js must surface an explicit note when output nodes exist but produced no text"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduled_menu_lists_digests_only_when_schedules_exist() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"mode-scheduled-btn\""),
        "index.html must carry the Scheduled mode button"
    );
    assert!(
        html.contains("data-mode=\"scheduled\"") && html.contains("id=\"view-scheduled\""),
        "index.html must wire the Scheduled mode to its view"
    );
    assert!(
        html.contains("id=\"sidebar-scheduled\"") && html.contains("id=\"scheduled-tasks\""),
        "index.html must carry the sidebar list container for scheduled tasks"
    );
    let pos = |needle: &str| html.find(needle).expect("menu entry present");
    assert!(
        pos("data-mode=\"scheduled\"") < pos("data-mode=\"stories\""),
        "the Scheduled entry must sit before Stories in the menu"
    );
    assert!(
        pos("data-mode=\"blueprints\"") < pos("data-mode=\"sandboxes\""),
        "Sandboxes must sit after Blueprints in the menu"
    );
    let mode_js = reqwest::get(format!("{base}/static/mode.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        mode_js.contains("\"scheduled\"") && mode_js.contains("setScheduledEnabled"),
        "mode.js must register the scheduled mode and its visibility gate"
    );
    let view = reqwest::get(format!("{base}/static/scheduled-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        view.contains("/api/schedules/digests"),
        "scheduled-view.js must read the digests endpoint"
    );
    assert!(
        view.contains("setScheduledEnabled"),
        "scheduled-view.js must hide the menu entry when no schedule exists"
    );
    assert!(
        view.contains("mode.current() === \"scheduled\""),
        "scheduled-view.js must only highlight a task while the Scheduled mode is active"
    );
    assert!(
        !view.contains("closeChats") && !view.contains("nagentSidebar"),
        "scheduled-view.js must never close the chat list (user-vetoed accordion)"
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains(".sidebar-scheduled[hidden]"),
        "style.css must let the hidden attribute win over the sidebar list's display rule"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_highlight_only_in_discussion_mode() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("currentMode === 'discussion'"),
        "index.html must only highlight the active chat while the Discussion mode is active"
    );
    let sidebar = reqwest::get(format!("{base}/static/app-sidebar.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        sidebar.contains("modechange") && sidebar.contains("currentMode"),
        "app-sidebar.js must track the active mode for the chat highlight"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_send_button_cancels_native_form_submit() {
    // Clicking `#chat-send` (type="submit") relies on the `submit`
    // listener attached by chat-composer-view.js, whose onSubmit calls
    // `preventDefault()`; without that listener the browser performs a
    // native form submission and reloads the page. The listener used to
    // be gated on the shared wired.js WeakSet keyed by `#chat-form`,
    // which chat.js also marks — and chat.js is evaluated first (other
    // modules import it before chat-composer-view.js's script tag), so
    // the submit listener was skipped and the Send button reloaded the
    // page while Enter (which dispatches `nagent:composer-send`
    // directly) kept working. The composer must keep its own per-element
    // guard and must not share the wired.js set on `#chat-form`.
    let base = serve_once().await;
    let composer = reqwest::get(format!("{base}/static/chat-composer-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        composer.contains("addEventListener(\"submit\", onSubmit)")
            && composer.contains("e.preventDefault()"),
        "chat-composer-view.js must attach the submit listener whose onSubmit preventDefault()s the native form submission — without it the Send button reloads the page"
    );
    assert!(
        !composer.contains("/static/wired.js"),
        "chat-composer-view.js must not import the shared wired.js guard — gating the submit listener on the set keyed by #chat-form lets chat.js (evaluated first) mark the form and starve the listener again"
    );
}

// Regression guard for the diff drawer report: with the default
// `flex-shrink: 1`, the children of the `.sandbox-diff-drawer-body`
// flex column are compressed to fit the drawer height instead of
// overflowing, which clipped the file-head titles; the header stats
// also rendered as plain text without the diff-add/diff-del colors.
// Both fixes must stay: `flex-shrink: 0` on the drawer body children
// so the whole body scrolls, and `buildDiffCounts` for the stats.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn css_diff_drawer_scrolls_without_shrinking_files() {
    let base = serve_once().await;
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let mut drawer_rule_has_flex_shrink_zero = false;
    let mut depth = 0;
    let mut rule = String::new();
    for ch in css.chars() {
        if ch == '{' {
            depth += 1;
            rule.push(ch);
            continue;
        }
        if ch == '}' {
            rule.push(ch);
            depth -= 1;
            if depth == 0 {
                if rule.contains("sandbox-diff-drawer-body > *") && rule.contains("flex-shrink: 0")
                {
                    drawer_rule_has_flex_shrink_zero = true;
                    break;
                }
                rule.clear();
            }
            continue;
        }
        rule.push(ch);
    }
    assert!(
        drawer_rule_has_flex_shrink_zero,
        "style.css is missing `flex-shrink: 0` on the `.sandbox-diff-drawer-body > *` rule. Without it the flex algorithm compresses the diff file blocks to fit the drawer height and clips the file-head titles instead of letting the drawer body scroll."
    );

    let js = reqwest::get(format!("{base}/static/sandboxes-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("function buildDiffCounts(")
            && js.contains("buildDiffCounts(s.added, s.deleted)"),
        "sandboxes-view.js must build the diff header stats through buildDiffCounts so the +added/-deleted counts carry the diff-add/diff-del colors like the per-file counters"
    );
}

// Regression guard for the local_edit_file rich view (user report: the
// card rendered twice — an imperative sibling insert in
// resolveToolBubble plus a rehydrated widget in chat-messages-view.js —
// and outside the tool bubble). The rich content now lives INSIDE the
// Vue ToolCard/ToolEntry body after Arguments, rendered by
// ToolRichResult from chat/tool-cards.js; the old sibling-insert and
// widget paths must stay removed or the duplicate comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_renders_edit_card_for_local_edit_file() {
    let base = serve_once().await;
    let cards = reqwest::get(format!("{base}/static/chat/tool-cards.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        cards.contains("function buildEditCard(")
            && cards.contains("function parseToolRich(")
            && cards.contains("function stripWorktreePrefix("),
        "chat/tool-cards.js must keep the edit card builder, the shared parseToolRich parser and the worktree-prefix strip — without them the edit renders as raw JSON again"
    );
    let components = reqwest::get(format!("{base}/static/vue-components.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        components.contains("ToolRichResult") && components.contains("buildEditCard"),
        "vue-components.js must keep the ToolRichResult wiring (ToolCard + ToolEntry) so the edit summary renders inside the tool bubble, live and after reload"
    );
    let tools = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let view = reqwest::get(format!("{base}/static/chat-messages-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !tools.contains("renderEditCard(") && !view.contains("function editWidgets("),
        "the imperative renderEditCard sibling-insert and the editWidgets rehydrated widget must stay removed — both rendered the card outside the bubble and together produced the duplicate the user reported"
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains(".chat-edit-card")
            && css.contains("chat-edit-card__diff")
            && css.contains("chat-tool-card__body .chat-edit-card"),
        "style.css is missing the .chat-edit-card rules or the in-bubble override — the edit summary would render unstyled or as a separate widget"
    );
}

// Regression guard for the local_exec rich view, same in-bubble
// architecture as the edit card. The card must display the
// server-redacted `data.command` — never the raw `args.argv`, which
// can carry credentials (AGENTS.md §6 credential redaction).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_js_renders_exec_card_for_local_exec() {
    let base = serve_once().await;
    let cards = reqwest::get(format!("{base}/static/chat/tool-cards.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        cards.contains("function buildExecCard(") && cards.contains("safeStr(data.command)"),
        "chat/tool-cards.js must keep the exec card builder reading the redacted data.command — reading raw args.argv instead would re-display credentials the server redacted"
    );
    let components = reqwest::get(format!("{base}/static/vue-components.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        components.contains("ToolRichResult") && components.contains("buildExecCard"),
        "vue-components.js must keep the ToolRichResult wiring for local_exec so the exec summary renders inside the tool bubble, live and after reload"
    );
    let tools = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let view = reqwest::get(format!("{base}/static/chat-messages-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !tools.contains("renderExecCard(") && !view.contains("function execWidgets("),
        "the imperative renderExecCard sibling-insert and the execWidgets rehydrated widget must stay removed — they rendered the card outside the bubble and duplicated it"
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains(".chat-exec-card")
            && css.contains("chat-exec-card__command")
            && css.contains("chat-exec-card__output")
            && css.contains("chat-tool-card__body .chat-exec-card"),
        "style.css is missing the .chat-exec-card rules or the in-bubble override — the exec summary would render unstyled or as a separate widget"
    );
}

// ---------------------------------------------------------------------
// UX comfort bundle (plan 1798000000002): N13 quick actions, N3 retry,
// N2 CI log tail, N6 diff keyboard nav, N7 notification center, N9
// extended command-palette search. Substring-level guards so a future
// refactor that drops one of the wirings surfaces as a CI failure.
// ---------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_js_has_quick_actions() {
    // N13: every resolved tool card carries a row of contextual action
    // buttons (copy error / retry / open in GitHub / copy PromQL / copy
    // command). Without `renderQuickActions` the row never renders.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("renderQuickActions"),
        "tools.js is missing renderQuickActions — N13 quick actions not implemented."
    );
    assert!(
        js.contains("chat-tool-quick-actions"),
        "tools.js is missing the quick-actions CSS class."
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains("chat-tool-quick-actions"),
        "style.css is missing .chat-tool-quick-actions rules."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_js_has_retry_action() {
    // N3: errored tool cards carry a Retry action that pre-fills the
    // composer with the failure + the original args as editable JSON.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("\"Retry\"") || js.contains("'Retry'"),
        "tools.js is missing the Retry quick action — N3 not implemented."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_ci_log_tail() {
    // N2: the CI section of the run drawer renders the log tail of
    // failed jobs inside a collapsible <details>. The endpoint already
    // ships `log_excerpt`; dropping the template element would hide it.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("bp-run-ci-log"),
        "index.html is missing the CI log tail details element — N2 not implemented."
    );
    assert!(
        html.contains("j.log_excerpt"),
        "index.html CI template does not render j.log_excerpt."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandboxes_view_has_diff_keyboard_nav() {
    // N6: the diff drawer supports j/k file navigation and the `a`
    // toggle-all shortcut, with a hint in the drawer header.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/sandboxes-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("sandbox-diff-kbd-hint"),
        "sandboxes-view.js is missing the keyboard hint — N6 not implemented."
    );
    assert!(
        js.contains("e.key === \"j\"") || js.contains("e.key === 'j'"),
        "sandboxes-view.js is missing j/k keyboard navigation."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_notifications_bell_and_panel() {
    // N7: the sidebar bell + the notification panel + the module that
    // wires them. The bell lives inside the app-shell template so it
    // never leaks to anonymous visitors.
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"notifications-bell\""),
        "missing #notifications-bell"
    );
    assert!(
        html.contains("id=\"notifications-panel\""),
        "missing #notifications-panel"
    );
    assert!(
        html.contains("/static/notifications.js"),
        "missing notifications.js script"
    );
    let template_open = html
        .find("<template id=\"app-shell-template\"")
        .expect("app-shell-template must be present");
    let template_close = html.rfind("</template>").expect("template must be closed");
    let bell_pos = html
        .find("id=\"notifications-bell\"")
        .expect("#notifications-bell must be present");
    assert!(
        bell_pos > template_open && bell_pos < template_close,
        "#notifications-bell must live inside <template id=\"app-shell-template\"> so it is absent from the DOM for anonymous users."
    );
    let js = reqwest::get(format!("{base}/static/notifications.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("/api/notifications"),
        "notifications.js does not call the notification-center API."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_palette_has_extended_search() {
    // N9: the command palette falls back to remote content search
    // (message snippets via the S4 endpoint + skill names) when the
    // query matches no command.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/command-palette.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("searchEverything"),
        "command-palette.js is missing searchEverything — N9 not implemented."
    );
    assert!(
        js.contains("/v1/chat/search/messages"),
        "command-palette.js does not call the S4 message search endpoint."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandboxes_view_has_llm_commit_draft() {
    // The commit / publish dialogs carry a "Draft with LLM" button
    // that fills the message textarea from the server-side draft
    // route; dropping the wiring would silently lose the feature.
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/sandboxes-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("Draft with LLM"),
        "sandboxes-view.js is missing the LLM draft button — the commit/publish draft feature is not wired."
    );
    assert!(
        js.contains("/commit-message"),
        "sandboxes-view.js does not call the commit-message draft endpoint."
    );
    assert!(
        js.contains("commit-model-select"),
        "sandboxes-view.js is missing the model selector — the draft pane cannot pick a model."
    );
    assert!(
        js.contains("llm_model_groups"),
        "sandboxes-view.js does not populate the model selector from the usual model groups."
    );
}
