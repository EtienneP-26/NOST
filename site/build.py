#!/usr/bin/env python3
"""Build the NOST website into site/dist/ from the Markdown documentation."""

import html
import json
import posixpath
import re
import shutil
import sys
import tomllib
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlsplit

import markdown

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
DIST = SITE / "dist"
BASE = "https://etiennep-26.github.io/NOST/"
PREFIX = urlsplit(BASE).path
REPO = "https://github.com/EtienneP-26/NOST/blob/main/"
SUMMARY = (
    "Persistent terminal sessions over SSH. Native scrollback, simple copy-paste, "
    "built for humans and AI agents."
)
ORDER = [
    "getting-started", "concepts", "commands", "for-agents", "copy-paste", "ssh", "phone",
    "troubleshooting", "faq", "architecture", "security", "contributing", "changelog", "roadmap",
]
ROOT_DOCS = ["SECURITY.md", "CONTRIBUTING.md", "CHANGELOG.md", "ROADMAP.md"]
FENCE = re.compile(r"^([ \t]*)(```+|~~~+)[^\n]*\n(.*?)^[ \t]*\2[ \t]*$", re.M | re.S)
LINK = re.compile(r"(\]\()([^)\s]+)(\))")
HREF = re.compile(r'((?:href|src)=")([^"]*)(")')


class BuildError(Exception):
    """A problem that must fail the build."""


def slugify(value, separator):
    """Return the anchor GitHub gives to a heading."""
    return re.sub(r"[^\w\- ]", "", value.strip().lower()).replace(" ", separator)


def sources():
    """Map each page name to its Markdown file, in navigation order."""
    found = {path.stem: path for path in sorted((ROOT / "docs").glob("*.md"))}
    found.update({name[:-3].lower(): ROOT / name for name in ROOT_DOCS})
    rank = {name: index for index, name in enumerate(ORDER)}
    return {name: found[name] for name in sorted(found, key=lambda n: rank.get(n, len(ORDER)))}


def extract_fences(text):
    """Replace fenced blocks, even inside lists, with placeholders."""
    blocks = []

    def stash(match):
        """Store one block and return its placeholder."""
        indent = len(match[1])
        lines = [line[min(indent, len(line) - len(line.lstrip())):] for line in match[3].split("\n")]
        blocks.append("<pre><code>" + html.escape("\n".join(lines), quote=False) + "</code></pre>")
        return f"{' ' * (-(-indent // 4) * 4)}@@CODE{len(blocks) - 1}@@"

    return FENCE.sub(stash, text), blocks


def render(path):
    """Convert one document to a dict with its title, description, body and headings."""
    text, blocks = extract_fences(path.read_text(encoding="utf-8"))
    md = markdown.Markdown(
        extensions=["tables", "toc", "sane_lists"],
        extension_configs={"toc": {"slugify": slugify}},
    )
    body = md.convert(text)
    body = body.replace("\\|", "|")  # GitHub drops this table escape, even inside code
    body = re.sub(r"(?:<p>)?@@CODE(\d+)@@(?:</p>)?", lambda m: blocks[int(m[1])], body)
    title = md.toc_tokens[0]["name"] if md.toc_tokens else path.stem
    first = re.search(r"<p>(.*?)</p>", body, re.S)
    plain = " ".join(re.sub(r"<[^>]+>", "", first[1]).split()) if first else SUMMARY
    return {
        "path": path,
        "title": html.unescape(title),
        "description": html.unescape(plain)[:200],
        "body": body,
        "toc": md.toc_tokens,
        "ids": set(re.findall(r' id="([^"]+)"', body)),
    }


def heading_ids(path):
    """Return the anchors of a Markdown file that has no page."""
    return render(path)["ids"]


def published_url(path, pages):
    """Return the URL of a repository file that the site publishes, or None."""
    for name, page in pages.items():
        if page["path"] == path:
            return f"{BASE}docs/{name}/"
    if path.parent == ROOT / "docs" / "schemas":
        return f"{BASE}docs/schemas/{path.name}"
    if path.parent == SITE / "casts" and path.suffix == ".svg":
        return f"{BASE}casts/{path.name}"
    return None


def resolve(target, source, pages, raw=False):
    """Turn a link written in a document into a site or repository URL."""
    if urlsplit(target).scheme:
        return target
    file_part, _, anchor = target.partition("#")
    path = (source.parent / file_part).resolve() if file_part else source
    if not path.is_relative_to(ROOT) or not path.is_file():
        raise BuildError(f"{source.relative_to(ROOT)}: broken link {target}")
    url = published_url(path, pages)
    if anchor and path.suffix == ".md":
        page = next((p for p in pages.values() if p["path"] == path), None)
        if anchor not in (page["ids"] if page else heading_ids(path)):
            raise BuildError(f"{source.relative_to(ROOT)}: broken anchor {target}")
    if url is None:
        url = REPO + posixpath.join(*path.relative_to(ROOT).parts)
    elif raw and path.suffix == ".md":
        url = url.rstrip("/") + ".md"
    return url + (f"#{anchor}" if anchor else "")


def rewrite_html(page, pages):
    """Rewrite the links of a rendered page."""
    def swap(match):
        """Rewrite one attribute."""
        url = resolve(html.unescape(match[2]), page["path"], pages)
        if url.startswith(BASE):
            url = PREFIX + url[len(BASE):]
        return match[1] + html.escape(url) + match[3]

    return HREF.sub(swap, page["body"])


def raw_markdown(page, pages):
    """Return the source text with its links made absolute, code blocks untouched."""
    text = page["path"].read_text(encoding="utf-8")

    def rewrite(chunk):
        """Rewrite the links of a piece of prose."""
        return LINK.sub(lambda m: m[1] + resolve(m[2], page["path"], pages, raw=True) + m[3], chunk)

    parts, last = [], 0
    for fence in FENCE.finditer(text):
        parts += [rewrite(text[last:fence.start()]), fence[0]]
        last = fence.end()
    return "".join(parts) + rewrite(text[last:])


def fill(template, values):
    """Substitute every {{name}} placeholder in one pass."""
    def value(match):
        """Return the value of one placeholder."""
        if match[1] not in values:
            raise BuildError(f"unknown placeholder {match[0]}")
        return values[match[1]]

    return re.sub(r"\{\{(\w+)\}\}", value, template)


def jsonld(version):
    """Return the SoftwareApplication description as JSON safe inside a script tag."""
    data = {
        "@context": "https://schema.org",
        "@type": "SoftwareApplication",
        "name": "NOST",
        "description": SUMMARY,
        "url": BASE,
        "softwareVersion": version,
        "applicationCategory": "DeveloperApplication",
        "operatingSystem": "Linux",
        "license": "https://opensource.org/license/mit",
        "offers": {"@type": "Offer", "price": "0", "priceCurrency": "USD"},
    }
    return json.dumps(data).replace("<", "\\u003c")


def script_tag(data):
    """Wrap JSON-LD in its script element."""
    return f'<script type="application/ld+json">{data}</script>'


def doc_nav(pages, current):
    """Build the list of documentation pages, marking the current one."""
    items = []
    for name, page in pages.items():
        mark = ' aria-current="page"' if name == current else ""
        items.append(f'<li><a href="{PREFIX}docs/{name}/"{mark}>{html.escape(page["title"])}</a></li>')
    return "<ul>" + "".join(items) + "</ul>"


def toc_list(tokens):
    """Build the nested table of contents from heading tokens."""
    if not tokens:
        return ""
    items = "".join(
        f'<li><a href="#{t["id"]}">{t["name"]}</a>{toc_list(t["children"])}</li>' for t in tokens
    )
    return f"<ul>{items}</ul>"


def page_toc(page):
    """Return the headings below the page title."""
    tokens = page["toc"]
    if len(tokens) == 1 and tokens[0]["level"] == 1:
        tokens = tokens[0]["children"]
    return toc_list(tokens)


def write(relative, text):
    """Write a text file below dist/."""
    target = DIST / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")


def write_doc(relative, template, meta, version):
    """Fill the documentation template and write the result."""
    values = {key: html.escape(meta[key]) for key in ("title", "description", "url")}
    values.update(nav=meta["nav"], toc=meta["toc"], content=meta["content"])
    values.update(root=PREFIX, version=version, jsonld=script_tag(jsonld(version)))
    write(relative, fill(template, values))


def build_docs(pages, version):
    """Write every documentation page, its raw Markdown and the 404 page."""
    template = (SITE / "templates" / "doc.html").read_text(encoding="utf-8")
    for name, page in pages.items():
        meta = dict(page, url=f"{BASE}docs/{name}/", nav=doc_nav(pages, name))
        meta.update(toc=page_toc(page), content=rewrite_html(page, pages))
        write_doc(f"docs/{name}/index.html", template, meta, version)
        write(f"docs/{name}.md", raw_markdown(page, pages))
    missing = {
        "title": "Page not found",
        "description": "This page does not exist.",
        "url": f"{BASE}404.html",
        "nav": doc_nav(pages, None),
        "toc": "",
        "content": f'<h1>Page not found</h1><p><a href="{PREFIX}">Go to the home page</a>.</p>',
    }
    write_doc("404.html", template, missing, version)


def agent_block():
    """Return the block to paste into CLAUDE.md, taken from the agent guide."""
    guide = (ROOT / "docs" / "for-agents.md").read_text(encoding="utf-8")
    match = re.search(r"^## Block to paste[^\n]*\n\s*```markdown\n(.*?)^```", guide, re.M | re.S)
    if not match:
        raise BuildError("docs/for-agents.md: block to paste not found")
    return match[1].rstrip("\n")


def build_landing(version):
    """Fill the landing page template."""
    path = SITE / "templates" / "index.html"
    if not path.is_file():
        raise BuildError("site/templates/index.html is missing")
    template = path.read_text(encoding="utf-8")
    data = jsonld(version)
    values = {
        "base": BASE,
        "version": version,
        "agent_block": html.escape(agent_block()),
        "jsonld": data if "application/ld+json" in template else script_tag(data),
    }
    write("index.html", fill(template, values))


def build_index_files(pages):
    """Write llms.txt, llms-full.txt, sitemap.xml and robots.txt."""
    links = "".join(
        f"- [{p['title']}]({BASE}docs/{n}.md): {p['description']}\n" for n, p in pages.items()
    )
    write("llms.txt", f"# NOST\n\n> {SUMMARY}\n\n## Documentation\n\n{links}")
    full = "\n\n".join((DIST / "docs" / f"{n}.md").read_text(encoding="utf-8") for n in pages)
    write("llms-full.txt", full)
    urls = [BASE] + [f"{BASE}docs/{name}/" for name in pages]
    entries = "".join(f"  <url><loc>{url}</loc></url>\n" for url in urls)
    write(
        "sitemap.xml",
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        f'<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n{entries}</urlset>\n',
    )
    write("robots.txt", f"User-agent: *\nAllow: /\n\nSitemap: {BASE}sitemap.xml\n")


def copy_assets():
    """Copy the style sheet, the script, the JSON Schema and the cast SVGs."""
    groups = [
        (SITE / "static", "*", DIST / "static"),
        (ROOT / "docs" / "schemas", "*.json", DIST / "docs" / "schemas"),
        (SITE / "casts", "*.svg", DIST / "casts"),
    ]
    for folder, pattern, target in groups:
        for path in folder.glob(pattern):
            target.mkdir(parents=True, exist_ok=True)
            shutil.copy(path, target / path.name)


class Links(HTMLParser):
    """Collect the links and anchors of a page."""

    def __init__(self):
        """Start with nothing collected."""
        super().__init__()
        self.links, self.ids = [], set()

    def handle_starttag(self, tag, attrs):
        """Record href, src and id attributes."""
        for key, value in attrs:
            if key in ("href", "src") and value:
                self.links.append(value)
            elif key == "id":
                self.ids.add(value)


def parse(path):
    """Return the links and anchors of an HTML file."""
    parser = Links()
    parser.feed(path.read_text(encoding="utf-8"))
    return parser


def target_file(page, link):
    """Return the dist file a link points to, or None for an external link."""
    if link.startswith(BASE):
        link = PREFIX + link[len(BASE):]
    parts = urlsplit(link)
    if parts.scheme or parts.netloc:
        return None
    if not parts.path:
        return page
    if parts.path.startswith(PREFIX):
        path = DIST / parts.path[len(PREFIX):]
    elif parts.path.startswith("/"):
        raise BuildError(f"{page.relative_to(DIST)}: link outside {PREFIX}: {link}")
    else:
        path = (page.parent / parts.path).resolve()
    return path / "index.html" if path.is_dir() else path


def check_links():
    """Fail on any internal link or anchor that does not exist in the output."""
    pages = {path: parse(path) for path in DIST.rglob("*.html")}
    errors = []
    for page, found in pages.items():
        for link in found.links:
            target = target_file(page, link)
            if target is None:
                continue
            anchor = urlsplit(link).fragment
            bad = not target.is_file() or (anchor and target in pages and anchor not in pages[target].ids)
            if bad:
                errors.append(f"{page.relative_to(DIST)}: broken link {link}")
    if errors:
        raise BuildError("\n".join(errors))


def build():
    """Build the whole site from scratch."""
    with open(ROOT / "Cargo.toml", "rb") as handle:
        version = tomllib.load(handle)["package"]["version"]
    shutil.rmtree(DIST, ignore_errors=True)
    pages = {name: render(path) for name, path in sources().items()}
    copy_assets()
    build_docs(pages, version)
    build_landing(version)
    build_index_files(pages)
    check_links()


if __name__ == "__main__":
    try:
        build()
    except BuildError as error:
        sys.exit(f"build failed:\n{error}")
