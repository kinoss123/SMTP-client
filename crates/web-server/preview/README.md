# Rendered previews

Open **`index.html`** in a browser. It links to the two rendered pages:

- `dashboard.html` — queue metrics, compose form, latest jobs
- `job_detail.html` — recipients, attempts, SMTP transcript

What these are:

- static snapshots of the Askama templates in `../templates/`, filled with sample data;
- they link to `style.css`, a generated copy of `../static/style.css`, so the folder is
  self-contained and works from `file://` or from a static server rooted here;
- the `<script>` blocks (auto-refresh, retry) are removed, so they are not interactive.

What these are **not**:

- they are not used by the server;
- they are not a substitute for `templates/`.

## Why the templates look broken in a browser

`../templates/dashboard.html` and `../templates/job_detail.html` are **Askama
templates**. The `{{ ... }}` and `{% ... %}` blocks are resolved by
`cargo run -p web-server`; a browser, a static file server, or an editor preview can only
show the raw placeholders. Serving the `templates/` directory as a website is the
reason a page can look like this:

```text
{{ metrics.total }}   {% if jobs.is_empty() %}   {% for job in jobs %}
```

The fix is to view `preview/index.html`, or run the server:

```bash
cargo run -p web-server       # http://127.0.0.1:8080
```

Do not point a static file server at `templates/`.

## Regenerating

The snapshots are produced by `render.py`, a small renderer for the subset of Askama
syntax these templates use (`if`, `if let Some(..)`, `for`, `{{ }}`, `{# #}`). From the
crate root:

```bash
python3 preview/render.py . preview
```

The script also copies `static/style.css` to `preview/style.css`.

Update the sample data inside `render.py` when the template shapes change, and extend
the parser if a new template construct is introduced. When in doubt, the running server
is the source of truth.
