#!/usr/bin/env python3
"""Tiny Askama-subset renderer used only to produce static previews for design review."""
import html
import re
import sys

TOKEN = re.compile(r"(\{\{.*?\}\}|\{%.*?%\}|\{#.*?#\})", re.S)


class L(list):
    def len(self):
        return len(self)

    def is_empty(self):
        return len(self) == 0


class Dot:
    def __init__(self, **kw):
        self.__dict__.update(kw)


class Str(str):
    def as_str(self):
        return str(self)


def lookup(env, path):
    parts = path.split(".")
    value = env if parts[0] == "self" else env[parts[0]]
    for part in parts[1:] if parts[0] == "self" else parts[1:]:
        call = part.endswith("()")
        name = part[:-2] if call else part
        value = getattr(value, name) if not isinstance(value, dict) else value[name]
        if call:
            value = value()
    if callable(value):
        value = value()
    return value


def eval_expr(expr, env):
    expr = expr.strip()
    if "==" in expr:
        left, right = expr.split("==", 1)
        return lookup(env, left.strip()) == eval_literal(right.strip())
    if ">" in expr:
        left, right = expr.split(">", 1)
        return lookup(env, left.strip()) > eval_literal(right.strip())
    if expr.startswith("(("):
        expr = expr[2:-2]
    return lookup(env, expr)


def eval_literal(text):
    text = text.strip()
    if len(text) >= 2 and text[0] == text[-1] == '"':
        return text[1:-1]
    return int(text)


def parse(tokens, i, stop):
    """Return (nodes, next_index). Nodes: ('text', s) | ('var', expr) | ('loop', src, body) | ('if', branches)."""
    nodes = []
    while i < len(tokens):
        tok = tokens[i]
        if tok.startswith("{#"):
            i += 1
            continue
        if tok.startswith("{{"):
            nodes.append(("var", tok[2:-2].strip()))
            i += 1
            continue
        if tok.startswith("{%"):
            inner = tok[2:-2].strip()
            if inner in stop:
                return nodes, i, inner
            if inner.startswith("if let Some("):
                name, src = re.match(r"if let Some\((\w+)\) = (.+)", inner).groups()
                body, i, term = parse(tokens, i + 1, {"else", "endif"})
                branches = [(f"let:{name}:{src}", body)]
                if term == "else":
                    other, i, term = parse(tokens, i + 1, {"endif"})
                    branches.append((None, other))
                i += 1
                nodes.append(("if", branches))
                continue
            if inner.startswith("if "):
                cond = inner[3:].strip()
                body, i, term = parse(tokens, i + 1, {"else", "endif"})
                branches = [(cond, body)]
                if term == "else":
                    other, i, term = parse(tokens, i + 1, {"endif"})
                    branches.append((None, other))
                i += 1
                nodes.append(("if", branches))
                continue
            if inner.startswith("for "):
                var, src = re.match(r"for (\w+) in (.+)", inner).groups()
                body, i, term = parse(tokens, i + 1, {"endfor"})
                i += 1
                nodes.append(("loop", var, src.strip(), body))
                continue
            raise SystemExit(f"unsupported tag: {inner}")
        nodes.append(("text", tok))
        i += 1
    return nodes, i, None


def render(nodes, env):
    out = []
    for node in nodes:
        kind = node[0]
        if kind == "text":
            out.append(node[1])
        elif kind == "var":
            out.append(html.escape(str(eval_expr(node[1], env)), quote=True))
        elif kind == "loop":
            _, var, src, body = node
            for item in lookup(env, src):
                child = dict(env)
                child[var] = item
                out.append(render(body, child))
        elif kind == "if":
            for cond, body in node[1]:
                if cond is None:
                    out.append(render(body, env))
                    break
                if cond.startswith("let:"):
                    _, name, src = cond.split(":", 2)
                    value = lookup(env, src)
                    if value is not None:
                        child = dict(env)
                        child[name] = value
                        out.append(render(body, child))
                        break
                elif eval_expr(cond, env):
                    out.append(render(body, env))
                    break
    return "".join(out)


def run(template, out_file, env, banner):
    source = open(template, encoding="utf-8").read()
    tokens = [t for t in TOKEN.split(source) if t]
    nodes, _, _ = parse(tokens, 0, set())
    body = render(nodes, env)
    body = body.replace('href="/static/style.css"', 'href="style.css"')
    body = re.sub(r"<script>.*?</script>", "", body, flags=re.S)
    notice = (
        '<p class="flash" role="note">Static preview · sample data · the API is not running '
        "on this page.</p>\n"
    )
    body = body.replace('<main class="container">', '<main class="container">\n        ' + notice, 1)
    banner_html = f"<!-- {banner} -->\n"
    with open(out_file, "w", encoding="utf-8") as fh:
        fh.write(banner_html + body)
    print("wrote", out_file, len(body), "bytes")


if __name__ == "__main__":
    base = sys.argv[1]
    out = sys.argv[2]

    jobs = L(
        [
            Dot(
                job_id="8f2c1a94-dashboard-demo",
                subject=Str("Báo cáo đồ án Distributed Systems"),
                target_host="smtp.gmail.com",
                target_port=587,
                tls_mode=Str("STARTTLS"),
                status=Str("DELIVERED"),
                attempt_count=1,
                max_attempts=5,
                last_error=None,
            ),
            Dot(
                job_id="1c7e55b0-dashboard-demo",
                subject=Str("Weekly status"),
                target_host="127.0.0.1",
                target_port=2525,
                tls_mode=Str("PLAIN"),
                status=Str("QUEUED"),
                attempt_count=0,
                max_attempts=5,
                last_error=None,
            ),
            Dot(
                job_id="42aa90cd-dashboard-demo",
                subject=Str("Invoice #42"),
                target_host="smtp.gmail.com",
                target_port=465,
                tls_mode=Str("IMPLICIT_TLS"),
                status=Str("DEAD_LETTER"),
                attempt_count=5,
                max_attempts=5,
                last_error=Str("Permanent SMTP error (550): 5.1.1 recipient address rejected"),
            ),
        ]
    )

    run(
        f"{base}/templates/dashboard.html",
        f"{out}/dashboard.html",
        {
            "metrics": Dot(
                total=12,
                queued=3,
                claimed=1,
                delivered=6,
                retry_scheduled=1,
                dead_letter=1,
            ),
            "jobs": jobs,
            "default_from": "me@gmail.com",
            "default_host": "smtp.gmail.com",
            "default_port": 587,
            "default_tls_mode": "STARTTLS",
        },
        "Static preview of templates/dashboard.html rendered with sample data. "
        "The live page is produced by crates/web-server (Askama); this file is not used at runtime.",
    )

    transcript = L(
        [
            Dot(
                index=1,
                lines=L(
                    [
                        Dot(sequence_no=1, direction=Str("SYSTEM"), content="TCP connected to smtp.gmail.com:587 (mode=STARTTLS)"),
                        Dot(sequence_no=2, direction=Str("SERVER"), content="220 smtp.gmail.com ESMTP"),
                        Dot(sequence_no=3, direction=Str("CLIENT"), content="EHLO smtp-client.local"),
                        Dot(sequence_no=4, direction=Str("SERVER"), content="250-smtp.gmail.com at your service"),
                        Dot(sequence_no=5, direction=Str("CLIENT"), content="AUTH PLAIN [REDACTED]"),
                        Dot(sequence_no=6, direction=Str("SERVER"), content="235 2.7.0 Accepted"),
                        Dot(sequence_no=7, direction=Str("CLIENT"), content="MAIL FROM:<me@gmail.com>"),
                        Dot(sequence_no=8, direction=Str("SERVER"), content="451 4.3.0 Temporary system problem; retry"),
                    ]
                ),
            ),
            Dot(
                index=2,
                lines=L(
                    [
                        Dot(sequence_no=1, direction=Str("SYSTEM"), content="TCP connected to smtp.gmail.com:587 (mode=STARTTLS)"),
                        Dot(sequence_no=2, direction=Str("SERVER"), content="220 smtp.gmail.com ESMTP"),
                        Dot(sequence_no=3, direction=Str("CLIENT"), content="MAIL FROM:<me@gmail.com>"),
                        Dot(sequence_no=4, direction=Str("SERVER"), content="250 2.1.0 OK"),
                        Dot(sequence_no=5, direction=Str("CLIENT"), content="DATA"),
                        Dot(sequence_no=6, direction=Str("SERVER"), content="250 2.0.0 OK  1701234567 abc123 - gsmtp"),
                    ]
                ),
            ),
        ]
    )

    run(
        f"{base}/templates/job_detail.html",
        f"{out}/job_detail.html",
        {
            "job": Dot(
                job_id="8f2c1a94-dashboard-demo",
                message_id="<3f7c9a01-4b2e-4c8d-9f10-a1b2c3d4e5f6@gmail.com>",
                subject=Str("Báo cáo đồ án Distributed Systems"),
                sender_address="me@gmail.com",
                target_host="smtp.gmail.com",
                target_port=587,
                tls_mode=Str("STARTTLS"),
                status=Str("DELIVERED"),
                last_error=None,
                recipients=L(
                    [
                        Dot(recipient_type=Str("TO"), recipient_address="you@example.com", delivery_status="DELIVERED"),
                        Dot(recipient_type=Str("CC"), recipient_address="team@example.com", delivery_status="DELIVERED"),
                        Dot(recipient_type=Str("BCC"), recipient_address="hidden@example.com", delivery_status="DELIVERED"),
                    ]
                ),
            ),
            "attempts": L(
                [
                    Dot(
                        attempt_number=1,
                        worker_id="worker-1",
                        outcome=Str("TRANSIENT_ERROR"),
                        smtp_reply_code=451,
                        error_detail=Str("Transient SMTP error (451): 4.3.0 Temporary system problem"),
                    ),
                    Dot(
                        attempt_number=2,
                        worker_id="worker-2",
                        outcome=Str("DELIVERED"),
                        smtp_reply_code=250,
                        error_detail=None,
                    ),
                ]
            ),
            "transcript_sessions": transcript,
            "multi_session": True,
        },
        "Static preview of templates/job_detail.html rendered with sample data. "
        "The live page is produced by crates/web-server (Askama); this file is not used at runtime.",
    )

    import shutil
    shutil.copyfile(f"{base}/static/style.css", f"{out}/style.css")
    print("copied style.css")
