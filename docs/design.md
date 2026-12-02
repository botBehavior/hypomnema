# hypomnema: design

## Rules

1. **Files are the truth.** hypomnema reads and writes your site's files and keeps no state of its own. Every view
   is rebuilt from disk. Delete hypomnema and the site still builds.
2. **Change only what was edited.** A front matter edit changes that field's text and nothing else. A file that
   can't round-trip byte for byte is shown read-only rather than rewritten.
3. **Loopback only.** It binds 127.0.0.1 and checks the `Host` of every request (see [Security](#security)).
4. **Nothing site-specific in code.** Sections, taxonomies, extra fields, design files and the leak check all come
   from your site and your config.

## Shape

```
browser ── hypomnema (Topcoat, 127.0.0.1) ──┬── your site: content/, templates/, static/, data/
   │                                        ├── zola build --drafts → a temp dir, served at /preview
   └── preview iframe ──────────────────────┴── git, your check script, your deploy command
```

- **Pages** are Topcoat pages: `/` (the desk), `/new`, `/design`, `/publish`.
- **Live parts** (search results, tag suggestions, the git status, the link panel) are shards that re-render when
  their inputs change.
- **Writes** are procedures. One write runs at a time, each a read-modify-write of one file, saved atomically.
- **The preview** is rebuilt when any site file is newer than the last build. The desk then reloads the iframe in
  place and keeps its scroll position.
- **Live:** a watcher compares the site's newest modification time every 400 ms and bumps a generation number.
  `/_live` is a long-poll on that number. The desk reloads its preview on every change, and refreshes itself on
  changes it didn't make, unless an edit is in progress. Preview pages opened on their own get a small reload
  script injected; it's never in the built site.
- **JavaScript** is `desk.js`: keyboard shortcuts, caret handling for `[[`, tag ghost-completion, and keeping the
  preview frame and editor in step.

## Site conventions

### Content

- Front matter is TOML between `+++` lines. YAML front matter, CRLF line endings and a byte-order mark make a file
  read-only.
- A section is a directory with an `_index.md`. New pages in a section become bundles (`slug/index.md`) if the
  section already uses bundles or is empty, and flat files (`slug.md`) otherwise.
- Taxonomies are read from `zola.toml` (or `config.toml`). Each gets a field with completion.
- Existing `[extra]` keys with string, number or boolean values get fields. hypomnema never adds `[extra]` keys.
- Links are inserted as `[Title](@/path/to/page.md)`, Zola's internal link form, so `zola build` checks them.

### Design tokens (`[design] tokens`)

A CSS file of custom properties, one per line:

```css
:root {
  /* == palette */
  --accent: #ff2e88;      /* the signal colour */
  --glow: 0.25;           /* glow strength, 0 to 1 */
  --measure: 68ch;
}
```

- `/* == name */` starts a group.
- A comment after the value is its label. A `a to b` range in the label sets a slider's range.
- `#rrggbb` gets a colour picker. A number with no unit or with px, rem, em, %, vw, vh, s or ms gets a slider.
  Anything else is a text field.
- Only the value text changes on save. The first declaration of a name is the one edited, so overrides inside
  media queries are left alone.

### Layout (`[design] layout`)

A TOML file with a `[[block]]` array, which your template reads (for example with `load_data`):

```toml
# The front page, top to bottom.

[[block]]
kind = "hero"
variant = "wordmark"      # wordmark | minimal
hidden = false

[[block]]
kind = "writing"
limit = 6
```

- Blocks can be moved, hidden, duplicated and removed. Their fields can be edited but not added.
- `kind` is fixed. To get another block of a kind, duplicate one.
- Comments stay with their block, and the file's opening comment stays at the top.

### Leak check (`[publish] check`)

A script in your site that builds `output` and exits non-zero if anything in it shouldn't be public. hypomnema runs
it from the site root and reads its output:

```
FAIL [label]
public/posts/x/index.html:12:the matched text
FAIL: a problem with no file
```

- A `FAIL [label]` line starts a group of findings. Each following `output/path:line:match` line becomes a
  finding linked to the page it came from. `grep -rno` prints exactly this.
- A `FAIL: message` line is a finding with no file.
- The exit code decides. Findings are only for display.

Publishing runs the check again itself and refuses if it fails, whatever the page showed earlier.

### Publishing (`[publish]`)

1. **Check:** run the script and refuse on failure.
2. **Commit:** commit only confirmed changes, meaning files outside any draft page. A draft bundle holds back its
   whole directory. The commit uses `author` as both author and committer, so the machine's own git identity never
   appears in the site's history.
3. **Deploy** (`[publish.deploy]`), one of:
   - `command = [...]`: run from the site root. Exit 0 means deployed; its output is the report. A leading `~/` in
     any argument is expanded.
   - `push = "remote"` (and optionally `branch`): `git push <remote> HEAD:<branch>`, for hosts that build from git.

hypomnema doesn't talk to any hosting API itself. For Cloudflare Workers static assets,
[edgepub](https://github.com/botBehavior/edgepub) does a versioned deploy, verifies that sampled pages match the
build byte for byte, load what they link to and carry the headers `_headers` promises, and rolls back if not.

## Security

hypomnema writes files and runs processes, and any page open in your browser can send requests to 127.0.0.1.

| Threat | Defence |
|---|---|
| Remote access | Binds loopback; refuses to start otherwise. |
| Cross-site requests (CSRF) | Topcoat's `OriginPolicy` (on by default) refuses cross-site writes. |
| DNS rebinding: a page re-points its own name at 127.0.0.1, so its requests are same-origin | `HostGuard` layer: every request (pages, shards, procedures, websocket, preview) must name `127.0.0.1`, `localhost` or `[::1]`. |
| Drafts read through a dev server | No `zola serve`, which answers any Host. The preview is a `zola build --drafts` served behind `HostGuard`. |
| Path tricks in requests | Content paths are relative, must end in `.md`, and must resolve inside `content/`, symlinks included. |
| Preview frame navigating away | Non-page links from the preview (the feed, other sites) open in a new tab. |
| Leaks in what's published | The site's own check gates every publish, and drafts are never committed. |

## Topcoat notes

Built on Topcoat 0.12.1. Notes for anyone building something similar.

What carried it:

- Pages, shards, procedures and signals in one Rust codebase, server-rendered, with almost no hand-written JS.
- A shard re-rendering as you type was fast enough for fuzzy search and live tag suggestions.
- Layers: the Host check is one pathless `Layer` that covers everything, the runtime websocket included.

What needed working around:

- **The `$(...)` expression language is small.** No `String::new()`, `vec!` or multi-segment paths: write
  `"".to_owned()`. Number literals may need a suffix (`1u64`) to match a signal's type. Reactive attributes are
  `:attr=$(…)`, and boolean attributes are `attr=(true)`.
- **Assets are bundled in a separate step.** `cargo build` doesn't run `topcoat asset bundle`, and the server
  silently serves the old bundle. `build.sh` runs both.
- **Navigation is browser-side.** A procedure can't redirect, so after creating a page the handler sets
  `location.href` through `raw!`.
- **`OriginPolicy` doesn't cover DNS rebinding.** It trusts `Sec-Fetch-Site: same-origin`, which a rebinding page
  gets. Add a Host check for anything local.
