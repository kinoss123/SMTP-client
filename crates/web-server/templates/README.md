# Templates, not static pages

This directory contains **Askama templates** used by `crates/web-server`:

- `dashboard.html` → rendered at `GET /`
- `job_detail.html` → rendered at `GET /jobs/:id`

`{{ ... }}` and `{% ... %}` are placeholders filled in by the Rust server. Opening a
file in a browser, an editor preview, or a static file server will always show the raw
template text — that is expected and not a rendering bug.

Use instead:

- **`../preview/index.html`** — rendered snapshots for design review (no server needed);
- **`cargo run -p web-server`** — the live application at `http://127.0.0.1:8080`.

Never serve this directory as a website.

Syntax notes for editing:

- the top `{# ... #}` comment is stripped at render time;
- output values are HTML-escaped automatically; do not add raw-URL filters;
- keep `data-retry-job` on the retry button — the dashboard script delegates clicks on
  that attribute after the queue panel is replaced by the 5-second refresh;
- keep the `id="metrics"` and `id="queue-panel"` elements, which the refresh swaps.
