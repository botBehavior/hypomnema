//! The desk: sidebar (sections, pages, finder, new), editor (front matter + body), preview.

use std::sync::Arc;

use tokio::sync::Mutex;
use topcoat::{
    Result,
    asset::{AssetBundle, RouterBuilderAssetExt, asset},
    context::{Cx, context},
    router::{
        Body, Router, RouterBuilderDiscoverExt, Slot,
        error::{bad_request, not_found},
        layout, module_router, page, path_param, query_params, route,
        response::Response,
    },
    runtime::{Event, RuntimeLayer, Signal, procedure, shard, signal},
    view::{View, component, view},
};

use crate::doc::{Doc, Field};
use crate::guard::HostGuard;
use crate::preview::Preview;
use crate::site::{Site, write_atomic};
use topcoat::view::ViewExt;

pub struct App {
    pub site: Site,
    pub preview: Preview,
    pub design: Option<crate::site::Design>,
    /// One writer at a time: every write is read-modify-write of a whole file.
    pub writes: Mutex<()>,
    pub publish: Option<crate::publish::Config>,
    /// One publish at a time.
    pub publishing: Mutex<()>,
    /// Bumped by the watcher whenever a site file changes, from anywhere.
    pub changes: tokio::sync::watch::Sender<u64>,
    /// When the desk last finished a write (ms since the epoch), to tell its own changes from outside ones.
    pub last_write_ms: std::sync::atomic::AtomicU64,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Held for the length of one write. Dropping it stamps the time, so the change the watcher
/// sees next is known to be the desk's own.
pub struct WriteGuard<'a> {
    _g: tokio::sync::MutexGuard<'a, ()>,
    app: &'a App,
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.app.last_write_ms.store(now_ms(), std::sync::atomic::Ordering::Relaxed);
    }
}

impl App {
    pub async fn write_lock(&self) -> WriteGuard<'_> {
        WriteGuard { _g: self.writes.lock().await, app: self }
    }
}

fn app(cx: &Cx) -> &Arc<App> {
    context::<Arc<App>>(cx)
}

pub fn router(state: Arc<App>) -> Router {
    module_router!()
        .assets(AssetBundle::load().unwrap())
        .discover()
        .with(state)
        .layer(HostGuard)
        .layer(RuntimeLayer::new())
        .build()
}

#[layout]
async fn root(cx: &Cx, slot: Slot<'_>) -> Result<impl View> {
    Ok(view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>"hypomnema"</title>
                <link rel="stylesheet" href=(asset!("styles.css"))>
                topcoat::dev::script()
                topcoat::runtime::script()
                <script src=(asset!("desk.js")) defer=(true)></script>
            </head>
            <body>(slot)</body>
        </html>
    })
}

#[query_params(error = bad_request)]
struct Open {
    file: Option<String>,
}

#[page]
async fn desk(cx: &Cx) -> Result<impl View> {
    let open = query_params::<Open>(cx)?.file.clone();
    let built = app(cx).preview.rebuild_if_stale().await;
    let first_rev = built.rev;
    let rev = signal(cx, move || first_rev);
    let doc = match &open {
        Some(rel) => {
            let path = app(cx).site.resolve(rel).ok_or_else(|| bad_request("not a content file"))?;
            let text = std::fs::read_to_string(&path).map_err(|_| not_found())?;
            Some((rel.clone(), Doc::parse(&text)))
        }
        None => None,
    };
    let url = open.as_deref().map(|r| app(cx).site.url_path(r)).unwrap_or_else(|| "/".to_owned());
    Ok(view! {
        <div class="desk">
            side(here: "edit".to_owned(), current: open.clone().unwrap_or_default(), rev: rev.clone())
            <section class="pane edit">
                match doc {
                    Some((rel, Ok(d))) => { editor(rel: rel, doc: d, rev: rev.clone()) }
                    Some((rel, Err(e))) => {
                        <div class="empty"><p>(rel) " can't be edited here:"</p><pre>(e.to_string())</pre></div>
                    }
                    None => { <div class="empty"><p>"Open something on the left, or start a new one."</p></div> }
                }
            </section>
            <section class="pane preview">
                build_error(rev: $(rev.get()))
                // :data-pages maps each page's URL to its file, so desk.js can open in the editor
                // whatever page the preview navigates to.
                <iframe id="preview" src=(format!("/preview{url}")) title="preview" :data-pages=(page_map(cx))></iframe>
                // desk.js watches this and reloads the frame in place, keeping its scroll.
                <span id="rev" hidden=(true) :data-rev=$(rev.get())></span>
            </section>
        </div>
    })
}

/// "url\tfile" per line, for every editable page.
fn page_map(cx: &Cx) -> String {
    let site = &app(cx).site;
    site.pages().iter().filter(|p| p.unreadable.is_none()).map(|p| format!("{}\t{}\n", site.url_path(&p.rel), p.rel)).collect()
}

#[shard]
async fn git_status(cx: &Cx, rev: u64) -> Result<impl View> {
    let _ = rev; // re-render after each write
    let s = crate::git::status(&app(cx).site.root).await;
    Ok(view! {
        if let Some(s) = s {
            <span class="git">(s.branch) " · " (s.changed) " changed"</span>
        }
    })
}

#[shard]
async fn tree(cx: &Cx, current: String, rev: u64) -> Result<impl View> {
    let _ = rev; // re-render after each write, so titles and badges stay current
    let site = &app(cx).site;
    let pages = site.pages();
    let sections = site.sections();
    Ok(view! {
        <nav class="tree">
            #[key(sec.dir.clone())]
            for sec in sections.iter().filter(|s| !s.dir.is_empty()) {
                <details open=(pages.iter().any(|p| p.section == sec.dir && p.rel == current))>
                <summary>(sec.title.as_str()) " " <small>(pages.iter().filter(|p| p.section == sec.dir).count().to_string())</small></summary>
                <ul>
                    #[key(p.rel.clone())]
                    for p in pages.iter().filter(|p| p.section == sec.dir) {
                        <li class=(if p.rel == current { "on" } else { "" })>
                            <a href=(format!("/?file={}", p.rel))>(p.title.as_str())</a>
                            if p.draft { <i class="badge">"draft"</i> }
                            if p.unreadable.is_some() { <i class="badge warn">"read-only"</i> }
                        </li>
                    }
                </ul>
                </details>
            }
        </nav>
    })
}

#[component]
async fn finder(cx: &Cx) -> Result<impl View> {
    let query = signal(cx, String::new);
    Ok(view! {
        <div class="finder">
            <input placeholder="find…" :value=$(query.get()) @input=$(|e: Event| query.set(e.target.value))>
            results(query: $(query.get()))
        </div>
    })
}

#[shard]
async fn results(cx: &Cx, query: String) -> Result<impl View> {
    let query: String = query.chars().take(200).collect();
    let site = &app(cx).site;
    let (hits, _took) = site.find(&query, 10);
    let in_bodies: Vec<_> = site.search_bodies(&query, 8).into_iter().filter(|(p, _)| !hits.iter().any(|h| h.rel == p.rel)).collect();
    Ok(view! {
        <ul class="hits">
            #[key(h.rel.clone())]
            for h in hits.iter() {
                <li><a href=(format!("/?file={}", h.rel))>(h.title.as_str())<small>(h.rel.as_str())</small></a></li>
            }
            #[key(format!("body:{}", b.0.rel))]
            for b in in_bodies.iter() {
                <li class="in-body"><a href=(format!("/?file={}", b.0.rel))>(b.0.title.as_str())<small>(b.1.as_str())</small></a></li>
            }
        </ul>
    })
}

/// The sidebar, the same shape on every page: the site (its design), + new, find, the tree.
#[component]
async fn side(cx: &Cx, here: String, current: String, rev: Signal<u64>) -> Result<impl View> {
    let a = app(cx);
    let site_name = a.site.sections().into_iter().find(|s| s.dir.is_empty()).map(|s| s.title).unwrap_or_else(|| "site".to_owned());
    let has_design = a.design.is_some();
    let design_class = if here == "design" { "site-link on" } else { "site-link" };
    let new_class = if here == "new" { "new-link on" } else { "new-link" };
    let pub_class = if here == "publish" { "pub-link on" } else { "pub-link" };
    let has_publish = a.publish.is_some();
    Ok(view! {
        <aside class="side">
            <header class="brand">"hypomnema" git_status(rev: $(rev.get()))</header>
            if has_design {
                <a class=(design_class) href="/design" title="design: tokens and layout">
                    <span>(site_name.as_str())</span><small>"design"</small>
                </a>
            } else {
                <span class="site-link"><span>(site_name.as_str())</span></span>
            }
            <a class=(new_class) href="/new"><b>"+"</b>" new"</a>
            finder()
            tree(current: current.clone(), rev: $(rev.get()))
            orphans(rev: $(rev.get()))
            if has_publish {
                <a class=(pub_class) href="/publish"><b>"⇪"</b>" publish"</a>
            }
            <p class="keys">"ctrl-k find · ctrl-s save · [[ link"</p>
        </aside>
    })
}

#[query_params(error = bad_request)]
struct NewIn {
    section: Option<String>,
}

/// + new: pick where it goes, then name it. Lands in the editor as a draft.
#[page("./new")]
async fn new(cx: &Cx) -> Result<impl View> {
    let a = app(cx);
    let built = a.preview.rebuild_if_stale().await;
    let first_rev = built.rev;
    let rev = signal(cx, move || first_rev);
    let chosen = query_params::<NewIn>(cx)?.section.clone();
    let sections: Vec<_> = a.site.sections().into_iter().filter(|s| !s.dir.is_empty()).collect();
    let pages = a.site.pages();
    let sec = chosen.as_ref().and_then(|c| sections.iter().find(|s| &s.dir == c).cloned());
    if chosen.is_some() && sec.is_none() {
        return Err(bad_request("no such section").into());
    }
    let preview = sec.as_ref().map(|s| format!("/preview/{}/", s.dir)).unwrap_or_else(|| "/preview/".to_owned());
    Ok(view! {
        <div class="desk">
            side(here: "new".to_owned(), current: String::new(), rev: rev.clone())
            <section class="pane edit flow">
                <ol class="steps">
                    <li class=(if sec.is_none() { "now" } else { "done" })><a href="/new">"where"</a></li>
                    <li class=(if sec.is_some() { "now" } else { "" })>"name"</li>
                    <li>"write"</li>
                </ol>
                match sec {
                    None => {
                        <h2 class="flow-q">"where does it go?"</h2>
                        <div class="cards">
                            #[key(s.dir.clone())]
                            for s in sections.iter() {
                                <a class="card" href=(format!("/new?section={}", s.dir))>
                                    <strong>(s.title.as_str())</strong>
                                    <small>(pages.iter().filter(|p| p.section == s.dir).count().to_string()) " here"</small>
                                </a>
                            }
                        </div>
                    }
                    Some(s) => { name_step(section: s.dir.clone(), section_title: s.title.clone()) }
                }
            </section>
            <section class="pane preview">
                <iframe id="preview" src=(preview) title="preview"></iframe>
                <span id="rev" hidden=(true) :data-rev=$(rev.get())></span>
            </section>
        </div>
    })
}

#[component]
async fn name_step(cx: &Cx, section: String, section_title: String) -> Result<impl View> {
    let title = signal(cx, String::new);
    let msg = signal(cx, String::new);
    Ok(view! {
        <h2 class="flow-q">"what's it called?" <small>"in " (section_title.as_str())</small></h2>
        <div class="name">
            <input class="big" autofocus=(true) placeholder="title" :value=$(title.get()) @input=$(|e: Event| title.set(e.target.value))>
            slug_hint(section: section.clone(), title: $(title.get()))
            <button class="go" @click=$(async |_e| {
                let r = create_page(section.clone(), title.get()).await;
                if r.is_ok() {
                    let rel = r.unwrap();
                    // Navigation is browser-only; the Rust side just consumes the binding.
                    raw!("location.href = '/?file=' + encodeURIComponent(${rel})", drop(rel));
                } else {
                    msg.set(r.unwrap_err());
                }
            })>"start writing →"</button>
            <p class="msg">$(msg.get())</p>
        </div>
    })
}

#[shard]
async fn slug_hint(cx: &Cx, section: String, title: String) -> Result<impl View> {
    let slug = crate::site::slugify(&title);
    Ok(view! {
        <p class="slug">"/" (section.as_str()) "/" <b>(if slug.is_empty() { "…".to_owned() } else { slug })</b> "/"</p>
    })
}

/// Send a draft to the desktop trash (recoverable), its whole bundle if it's one.
/// Refuses anything that isn't a draft: published pages leave through git, on purpose.
#[procedure]
async fn trash_draft(cx: &Cx, rel: String) -> Result<std::result::Result<String, String>> {
    let a = app(cx);
    let _w = a.write_lock().await;
    Ok(a.site.trash_draft(&rel).await.map(|()| rel).map_err(|e| e.to_string()))
}

#[procedure]
async fn create_page(cx: &Cx, section: String, title: String) -> Result<std::result::Result<String, String>> {
    let a = app(cx);
    let _w = a.write_lock().await;
    Ok(a.site.create(&section, &title).map_err(|e| e.to_string()))
}

#[component]
async fn editor(cx: &Cx, rel: String, doc: Doc, rev: Signal<u64>) -> Result<impl View> {
    let mut fields = vec![
        ("title".to_owned(), "title".to_owned(), doc.field_text(&Field::Title)),
        ("description".to_owned(), "description".to_owned(), doc.field_text(&Field::Description)),
        ("date".to_owned(), "date".to_owned(), doc.field_text(&Field::Date)),
    ];
    // Existing [extra] keys the form can edit: strings, string lists, bools, whole numbers.
    if let Some(extra) = doc.front.get("extra").and_then(|e| e.as_table_like()) {
        for (k, v) in extra.iter() {
            let editable = v.as_value().is_some_and(|v| v.is_str() || v.is_bool() || v.is_integer() || v.as_array().is_some_and(|a| a.iter().all(|x| x.is_str())));
            if editable {
                fields.push((format!("extra.{k}"), k.to_owned(), doc.field_text(&Field::Extra(k.to_owned()))));
            }
        }
    }
    let taxes: Vec<(String, String)> =
        app(cx).site.taxonomies().into_iter().map(|t| { let v = doc.field_text(&Field::Taxonomy(t.clone())); (t, v) }).collect();
    let draft = doc.is_draft();
    let body_text = doc.body.clone();
    let body = signal(cx, move || body_text.clone());
    let dirty = signal(cx, || false);
    let status = signal(cx, String::new);
    let file = rel.clone();
    let del_file = rel.clone();
    let arm = signal(cx, || false);
    Ok(view! {
        <div class="meta-form">
            <p class="path">(rel.as_str()) " " <span class="status">$(status.get())</span></p>
            #[key(f.0.clone())]
            for f in fields.iter() {
                field(rel: rel.clone(), key: f.0.clone(), label: f.1.clone(), initial: f.2.clone(), rev: rev.clone(), status: status.clone())
            }
            #[key(t.0.clone())]
            for t in taxes.iter() {
                terms_field(rel: rel.clone(), tax: t.0.clone(), initial: t.1.clone(), rev: rev.clone(), status: status.clone())
            }
            <label class="field">
                <span>"state"</span>
                <select @change=$(async |e: Event| {
                    let r = set_field(file.clone(), "draft".to_owned(), e.target.value).await;
                    if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                })>
                    <option value="true" selected=(draft)>"draft"</option>
                    <option value="false" selected=(!draft)>"ready"</option>
                </select>
            </label>
        </div>
        <textarea class="body" spellcheck="true" :value=$(body.get())
            @input=$(|e: Event| { body.set(e.target.value); dirty.set(true); })
            @change=$(async |_e| {
                let r = save_body(file.clone(), body.get()).await;
                if r.is_ok() { rev.set(r.unwrap()); dirty.set(false); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
            })></textarea>
        <div class="bar">
            <button @click=$(async |_e| {
                let r = save_body(file.clone(), body.get()).await;
                if r.is_ok() { rev.set(r.unwrap()); dirty.set(false); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
            }) class="save">"save"</button>
            <span class="dirty">$(if dirty.get() { "unsaved" } else { "" })</span>
            if draft {
                // Two clicks, no browser dialog: the first arms it, the second sends it to the trash.
                <button :class=$(if arm.get() { "del armed" } else { "del" }) @click=$(async |_e| {
                    if arm.get() {
                        let r = trash_draft(del_file.clone()).await;
                        if r.is_ok() { raw!("location.href = '/'"); } else { arm.set(false); status.set(r.unwrap_err()); }
                    } else {
                        arm.set(true);
                    }
                }) @blur=$(|_e| arm.set(false))>$(if arm.get() { "move to trash?" } else { "delete draft" })</button>
            }
        </div>
        linker()
        links_panel(rel: rel.clone(), rev: $(rev.get()))
    })
}

#[component]
async fn field(cx: &Cx, rel: String, key: String, label: String, initial: String, rev: Signal<u64>, status: Signal<String>) -> Result<impl View> {
    Ok(view! {
        <label class="field">
            <span>(label.as_str())</span>
            <input value=(initial.as_str()) @change=$(async |e: Event| {
                let r = set_field(rel.clone(), key.clone(), e.target.value).await;
                if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
            })>
        </label>
    })
}

/// Edit one front-matter field on disk, then rebuild the preview. Returns the build generation.
#[procedure]
async fn set_field(cx: &Cx, rel: String, key: String, text: String) -> Result<std::result::Result<u64, String>> {
    let a = app(cx);
    let Some(field) = Field::parse(&key, &a.site.taxonomies()) else {
        return Ok(Err(format!("{key} isn't an editable field")));
    };
    let r = edit(a, &rel, |d| d.set_field(&field, &text)).await;
    Ok(match r {
        Ok(()) => Ok(a.preview.rebuild().await.rev),
        Err(e) => Err(e),
    })
}

/// Replace the body, keeping the front matter exactly as it is on disk now.
#[procedure]
async fn save_body(cx: &Cx, rel: String, body: String) -> Result<std::result::Result<u64, String>> {
    let a = app(cx);
    let r = edit(a, &rel, |d| {
        d.body = body.clone();
        Ok(())
    })
    .await;
    Ok(match r {
        Ok(()) => Ok(a.preview.rebuild().await.rev),
        Err(e) => Err(e),
    })
}

/// Read-modify-write one file under the write lock, atomically.
async fn edit(a: &App, rel: &str, f: impl FnOnce(&mut Doc) -> anyhow::Result<()>) -> std::result::Result<(), String> {
    let _w = a.write_lock().await;
    let path = a.site.resolve(rel).ok_or("not a content file")?;
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut doc = Doc::parse(&text).map_err(|e| e.to_string())?;
    f(&mut doc).map_err(|e| e.to_string())?;
    let out = doc.to_string();
    if out != text {
        write_atomic(&path, &out).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[query_params(error = bad_request)]
struct LiveQ {
    since: Option<u64>,
}

/// Long-poll: answers "<generation> <external 0|1>" once the site has changed since `since`
/// (or after 25 s, or at once without `since`). The preview is rebuilt before answering, so a
/// reload right after sees the change.
#[route(GET "/_live")]
async fn live(cx: &Cx) -> Result<Response> {
    let a = app(cx);
    let since = query_params::<LiveQ>(cx)?.since;
    let mut rx = a.changes.subscribe();
    if let Some(since) = since {
        if *rx.borrow() <= since {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(25), rx.wait_for(|g| *g > since)).await;
        }
    }
    let generation = *rx.borrow();
    if since.is_some_and(|s| generation > s) {
        a.preview.rebuild_if_stale().await;
    }
    let external = now_ms().saturating_sub(a.last_write_ms.load(std::sync::atomic::Ordering::Relaxed)) > 1500;
    Ok(Response::builder()
        .header("content-type", "text/plain")
        .header("cache-control", "no-store")
        .body(Body::from(format!("{generation} {}", u8::from(external))))?)
}

/// Injected into preview pages (never into the built site): opened on their own, they reload
/// when the site changes. Inside the desk's frame it does nothing; the desk reloads the frame.
const PREVIEW_LIVE: &str = r#"<script>(async()=>{if(top!==self)return;let g=null;for(;;){try{const t=await(await fetch('/_live'+(g===null?'':'?since='+g),{cache:'no-store'})).text();const n=+t.split(' ')[0];if(g!==null&&n>g){location.reload();return}g=n}catch(e){await new Promise(r=>setTimeout(r,2000))}}})()</script>"#;

path_param!(*rest);

#[route(GET "/preview/{*rest}")]
async fn preview_file(cx: &Cx) -> Result<Response> {
    let segs: Vec<&str> = rest(cx).collect();
    serve_preview(cx, &segs).await
}

#[route(GET "/preview")]
async fn preview_root(cx: &Cx) -> Result<Response> {
    serve_preview(cx, &[]).await
}

async fn serve_preview(cx: &Cx, segs: &[&str]) -> Result<Response> {
    // A page request rebuilds if the site changed, so opening /preview/… directly is never stale.
    // Its assets (css, js, wasm) are then served from that same build.
    let is_page = segs.last().is_none_or(|l| l.is_empty() || l.ends_with(".html") || !l.contains('.'));
    if is_page {
        app(cx).preview.rebuild_if_stale().await;
    }
    let (mut bytes, ct) = app(cx).preview.file(segs).await.ok_or_else(not_found)?;
    if ct.starts_with("text/html") {
        let html = String::from_utf8_lossy(&bytes);
        let at = html.rfind("</body>").unwrap_or(html.len());
        bytes = format!("{}{PREVIEW_LIVE}{}", &html[..at], &html[at..]).into_bytes();
    }
    Ok(Response::builder()
        .header("content-type", ct)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(bytes))?)
}


#[component]
async fn terms_field(cx: &Cx, rel: String, tax: String, initial: String, rev: Signal<u64>, status: Signal<String>) -> Result<impl View> {
    let text = signal(cx, move || initial.clone());
    let key = format!("taxonomies.{tax}");
    let all_terms: String = app(cx).site.terms(&tax).into_iter().map(|(t, _)| t + "\n").collect();
    Ok(view! {
        <div class="field terms">
            <span>(tax.as_str())</span>
            // desk.js draws the best fuzzy match as ghost text inside the input; → accepts it.
            <div class="ghost-wrap">
                <span class="ghost" aria-hidden="true"></span>
                <input class="term-input" :data-terms=(all_terms) autocomplete="off" :value=$(text.get()) @input=$(|e: Event| text.set(e.target.value)) @change=$(async |e: Event| {
                    let r = set_field(rel.clone(), key.clone(), e.target.value).await;
                    if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                })>
            </div>
            term_hits(rel: rel.clone(), tax: tax.clone(), text: text.clone(), current: $(text.get()), rev: rev.clone(), status: status.clone())
        </div>
    })
}

/// Existing terms matching what's being typed after the last comma. Click to complete and save.
#[shard]
async fn term_hits(cx: &Cx, rel: String, tax: String, text: Signal<String>, current: String, rev: Signal<u64>, status: Signal<String>) -> Result<impl View> {
    let (head, last) = match current.rsplit_once(',') {
        Some((h, l)) => (format!("{}, ", h.trim_end()), l.trim().to_lowercase()),
        None => (String::new(), current.trim().to_lowercase()),
    };
    let have: Vec<String> = current.split(',').map(|t| t.trim().to_lowercase()).collect();
    let all = app(cx).site.terms(&tax);
    let hits: Vec<(String, usize, String)> = all
        .into_iter()
        .filter(|(t, _)| !have.contains(&t.to_lowercase()) && fuzzy(&t.to_lowercase(), &last))
        .take(8)
        // Completing adds ", " so the list stays open for the next term.
        .map(|(t, n)| { let next = format!("{head}{t}, "); (t, n, next) })
        .collect();
    let key = format!("taxonomies.{tax}");
    Ok(view! {
        <div class="term-hits">
            #[key(h.0.clone())]
            for h in hits.iter() {
                <button type="button" @click=$(async |_e| {
                    text.set(h.2.clone());
                    let r = set_field(rel.clone(), key.clone(), h.2.clone()).await;
                    if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                })>(h.0.as_str()) <small>(h.1)</small></button>
            }
        </div>
    })
}

/// `needle`'s characters appear in `hay` in order ("pqh" finds "pq-handshake").
fn fuzzy(hay: &str, needle: &str) -> bool {
    let mut h = hay.chars();
    needle.chars().filter(|c| !c.is_whitespace()).all(|c| h.any(|x| x == c))
}

/// The link picker: fuzzy-find a page, insert `[title](@/path)` at the body's caret.
#[component]
async fn linker(cx: &Cx) -> Result<impl View> {
    let query = signal(cx, String::new);
    Ok(view! {
        <div class="linker">
            <input placeholder="link to… ([[ in the body)" :value=$(query.get()) @input=$(|e: Event| query.set(e.target.value))>
            link_results(query: $(query.get()))
        </div>
    })
}

#[shard]
async fn link_results(cx: &Cx, query: String) -> Result<impl View> {
    let query: String = query.chars().take(200).collect();
    let (hits, _) = app(cx).site.find(&query, 6);
    let items: Vec<(String, String, String)> = hits
        .into_iter()
        .map(|p| {
            let md = format!("[{}](@/{})", p.title.replace('[', "\\[").replace(']', "\\]"), p.rel);
            (p.rel, p.title, md)
        })
        .collect();
    Ok(view! {
        <div class="hits">
            #[key(i.0.clone())]
            for i in items.iter() {
                <button type="button" @click=$(|_e| {
                    let md = i.2.clone();
                    raw!("window.hypoInsert(${md})", drop(md));
                })>(i.1.as_str()) <small>(i.0.as_str())</small></button>
            }
        </div>
    })
}

/// Links out of this page, links into it, and any that point at nothing.
#[shard]
async fn links_panel(cx: &Cx, rel: String, rev: u64) -> Result<impl View> {
    let _ = rev;
    let site = &app(cx).site;
    let pages = site.pages();
    let g = crate::links::Graph::build(site, &pages);
    let title = |r: &str| pages.iter().find(|p| p.rel == r).map_or_else(|| r.to_owned(), |p| p.title.clone());
    let out: Vec<(String, String)> = g.out.get(&rel).into_iter().flatten().map(|t| (t.clone(), title(t))).collect();
    let back: Vec<(String, String)> = g.back.get(&rel).into_iter().flatten().map(|t| (t.clone(), title(t))).collect();
    let broken: Vec<String> = g.broken.iter().filter(|(f, _)| *f == rel).map(|(_, t)| t.clone()).collect();
    Ok(view! {
        <div class="links">
            <div><h4>"links out"</h4>
                #[key(l.0.clone())]
                for l in out.iter() { <a href=(format!("/?file={}", l.0))>(l.1.as_str())</a> }
                if out.is_empty() { <i>"none"</i> }
            </div>
            <div><h4>"linked from"</h4>
                #[key(l.0.clone())]
                for l in back.iter() { <a href=(format!("/?file={}", l.0))>(l.1.as_str())</a> }
                if back.is_empty() { <i>"nothing yet"</i> }
            </div>
            if !broken.is_empty() {
                <div class="broken"><h4>"broken"</h4>
                    #[key(b.clone())]
                    for b in broken.iter() { <code>(format!("@/{b}"))</code> }
                </div>
            }
        </div>
    })
}

#[shard]
async fn orphans(cx: &Cx, rev: u64) -> Result<impl View> {
    let _ = rev;
    let site = &app(cx).site;
    let pages = site.pages();
    let g = crate::links::Graph::build(site, &pages);
    let lonely: Vec<(String, String)> = g.orphans(&pages).into_iter().map(|p| (p.rel.clone(), p.title.clone())).collect();
    Ok(view! {
        if !lonely.is_empty() {
            <nav class="tree orphans">
                <details>
                <summary>"unlinked " <small>(lonely.len().to_string())</small></summary>
                <ul>
                    #[key(o.0.clone())]
                    for o in lonely.iter() { <li><a href=(format!("/?file={}", o.0))>(o.1.as_str())</a></li> }
                </ul>
                </details>
            </nav>
        }
    })
}

#[shard]
async fn build_error(cx: &Cx, rev: u64) -> Result<impl View> {
    let _ = rev;
    let built = app(cx).preview.last().await;
    Ok(view! {
        if let Some(err) = built.error {
            <div class="build-error"><p>"zola build failed. The preview shows the last good build:"</p><pre>(err)</pre></div>
        }
    })
}


// ---------- design: tokens and layout ----------

fn design_file(cx: &Cx, which: fn(&crate::site::Design) -> Option<&String>) -> Option<std::path::PathBuf> {
    let a = app(cx);
    let d = a.design.as_ref()?;
    crate::site::Design::file(&a.site.root, which(d)?)
}

fn tokens_path(cx: &Cx) -> Option<std::path::PathBuf> {
    design_file(cx, |d| d.tokens.as_ref())
}

fn layout_path(cx: &Cx) -> Option<std::path::PathBuf> {
    design_file(cx, |d| d.layout.as_ref())
}

#[page("./design")]
async fn design(cx: &Cx) -> Result<impl View> {
    let a = app(cx);
    let d = a.design.clone().ok_or_else(not_found)?;
    let built = a.preview.rebuild_if_stale().await;
    let first_rev = built.rev;
    let rev = signal(cx, move || first_rev);
    let status = signal(cx, String::new);
    let toks = tokens_path(cx).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| crate::tokens::parse(&s)).unwrap_or_default();
    let mut groups: Vec<(String, Vec<crate::tokens::Token>)> = Vec::new();
    for t in toks {
        match groups.last_mut() {
            Some((g, v)) if *g == t.group => v.push(t),
            _ => groups.push((t.group.clone(), vec![t])),
        }
    }
    Ok(view! {
        <div class="desk">
            side(here: "design".to_owned(), current: String::new(), rev: rev.clone())
            <section class="pane edit design">
                <p class="path">"design " <span class="status">$(status.get())</span></p>
                if d.layout.is_some() {
                    <h2 class="pane-title">"layout " <small>(d.layout.clone().unwrap_or_default())</small></h2>
                    layout_blocks(rev: rev.clone(), status: status.clone(), current: $(rev.get()))
                }
                if d.tokens.is_some() {
                    <h2 class="pane-title">"tokens " <small>(d.tokens.clone().unwrap_or_default())</small></h2>
                    #[key(g.0.clone())]
                    for g in groups.iter() {
                        <h3 class="group">(if g.0.is_empty() { "tokens" } else { g.0.as_str() })</h3>
                        #[key(t.name.clone())]
                        for t in g.1.iter() {
                            token_row(name: t.name.clone(), value: t.value.clone(), note: t.note.clone(), kind: kind_tag(&t.kind), num: num_of(&t.kind), rev: rev.clone(), status: status.clone())
                        }
                    }
                }
            </section>
            <section class="pane preview">
                build_error(rev: $(rev.get()))
                <iframe id="preview" src=(format!("/preview{}", d.layout_url)) title="preview"></iframe>
                <span id="rev" hidden=(true) :data-rev=$(rev.get())></span>
            </section>
        </div>
    })
}

/// (kind, unit, min, max, step) flattened for the browser.
fn kind_tag(k: &crate::tokens::Kind) -> String {
    match k {
        crate::tokens::Kind::Color => "color".into(),
        crate::tokens::Kind::Number { .. } => "number".into(),
        crate::tokens::Kind::Text => "text".into(),
    }
}

fn num_of(k: &crate::tokens::Kind) -> (String, String, String, String, String) {
    match k {
        crate::tokens::Kind::Number { value, unit, min, max, step } => (value.to_string(), unit.clone(), min.to_string(), max.to_string(), step.to_string()),
        _ => Default::default(),
    }
}

#[component]
async fn token_row(cx: &Cx, name: String, value: String, note: String, kind: String, num: (String, String, String, String, String), rev: Signal<u64>, status: Signal<String>) -> Result<impl View> {
    let (n, unit, min, max, step) = num;
    let shown = signal(cx, move || n.clone());
    let n0 = shown.get_untracked();
    Ok(view! {
        <div class="token">
            <label>
                <code>(format!("--{name}"))</code>
                if !note.is_empty() { <small>(note.as_str())</small> }
            </label>
            if kind == "color" {
                <span class="ctl">
                    <input type="color" value=(value.as_str())
                        @input=$(|e: Event| { let v = e.target.value; raw!("window.hypoToken(${name}, ${v})", drop(v)); })
                        @change=$(async |e: Event| {
                            let r = set_token(name.clone(), e.target.value).await;
                            if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                        })>
                    <code class="val">(value.as_str())</code>
                </span>
            } else if kind == "number" {
                <span class="ctl">
                    <input type="range" min=(min.as_str()) max=(max.as_str()) step=(step.as_str()) value=(n0.as_str())
                        @input=$(|e: Event| { let v = e.target.value; shown.set(v.clone()); raw!("window.hypoToken(${name}, ${v} + ${unit})", drop(v)); })
                        @change=$(async |e: Event| {
                            let r = set_token_num(name.clone(), e.target.value, unit.clone()).await;
                            if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                        })>
                    <code class="val">$(shown.get()) (unit.as_str())</code>
                </span>
            } else {
                <span class="ctl">
                    <input value=(value.as_str())
                        @change=$(async |e: Event| {
                            let r = set_token(name.clone(), e.target.value).await;
                            if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                        })>
                </span>
            }
        </div>
    })
}

async fn write_design(cx: &Cx, path: Option<std::path::PathBuf>, f: impl FnOnce(&str) -> anyhow::Result<String>) -> std::result::Result<u64, String> {
    let a = app(cx);
    let path = path.ok_or("no such design file configured")?;
    {
        let _w = a.write_lock().await;
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let out = f(&text).map_err(|e| e.to_string())?;
        if out != text {
            write_atomic(&path, &out).map_err(|e| e.to_string())?;
        }
    }
    Ok(a.preview.rebuild().await.rev)
}

#[procedure]
async fn set_token(cx: &Cx, name: String, value: String) -> Result<std::result::Result<u64, String>> {
    Ok(write_design(cx, tokens_path(cx), |css| crate::tokens::set(css, &name, &value)).await)
}

#[procedure]
async fn set_token_num(cx: &Cx, name: String, num: String, unit: String) -> Result<std::result::Result<u64, String>> {
    let value = match crate::tokens::number_value(&num, &unit) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e.to_string())),
    };
    Ok(write_design(cx, tokens_path(cx), |css| crate::tokens::set(css, &name, &value)).await)
}

#[procedure]
async fn layout_op(cx: &Cx, op: String, i: usize, key: String, text: String) -> Result<std::result::Result<u64, String>> {
    use crate::layout::Op;
    let op = match op.as_str() {
        "up" => Op::Move { i, up: true },
        "down" => Op::Move { i, up: false },
        "toggle" => Op::ToggleHidden { i },
        "duplicate" => Op::Duplicate { i },
        "remove" => Op::Remove { i },
        "set" => Op::Set { i, key, text },
        _ => return Ok(Err("unknown operation".into())),
    };
    Ok(write_design(cx, layout_path(cx), |t| crate::layout::apply(t, &op)).await)
}

#[shard]
async fn layout_blocks(cx: &Cx, rev: Signal<u64>, status: Signal<String>, current: u64) -> Result<impl View> {
    let _ = current;
    let blocks = layout_path(cx).and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| crate::layout::blocks(&s).ok()).unwrap_or_default();
    let count = blocks.len();
    let items: Vec<(usize, crate::layout::Block)> = blocks.into_iter().enumerate().collect();
    Ok(view! {
        <ol class="blocks-ed">
            #[key(format!("{}-{}", b.0, b.1.kind))]
            for b in items.iter() {
                block_card(i: b.0, last: b.0 + 1 == count, block: b.1.clone(), rev: rev.clone(), status: status.clone())
            }
        </ol>
    })
}

#[component]
async fn block_card(cx: &Cx, i: usize, last: bool, block: crate::layout::Block, rev: Signal<u64>, status: Signal<String>) -> Result<impl View> {
    let hidden = block.hidden;
    let fields: Vec<(String, String, String, bool)> = block
        .fields
        .iter()
        .map(|(k, kind, text, note)| (k.clone(), text.clone(), note.clone(), matches!(kind, crate::layout::FieldKind::Int | crate::layout::FieldKind::Float)))
        .collect();
    Ok(view! {
        <li class=(if hidden { "block-ed off" } else { "block-ed" })>
            <div class="block-head">
                <strong>(block.kind.as_str())</strong>
                if hidden { <i class="badge">"hidden"</i> }
                <span class="block-btns">
                    <button type="button" disabled=(i == 0) title="move up" @click=$(async |_e| { let r = layout_op("up".to_owned(), i, "".to_owned(), "".to_owned()).await; if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); } })>"↑"</button>
                    <button type="button" disabled=(last) title="move down" @click=$(async |_e| { let r = layout_op("down".to_owned(), i, "".to_owned(), "".to_owned()).await; if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); } })>"↓"</button>
                    <button type="button" title="show or hide" @click=$(async |_e| { let r = layout_op("toggle".to_owned(), i, "".to_owned(), "".to_owned()).await; if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); } })>(if hidden { "show" } else { "hide" })</button>
                    <button type="button" title="duplicate" @click=$(async |_e| { let r = layout_op("duplicate".to_owned(), i, "".to_owned(), "".to_owned()).await; if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); } })>"dup"</button>
                    <button type="button" title="remove" @click=$(async |_e| { let r = layout_op("remove".to_owned(), i, "".to_owned(), "".to_owned()).await; if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); } })>"×"</button>
                </span>
            </div>
            <div class="block-fields">
                #[key(f.0.clone())]
                for f in fields.iter() {
                    <label class="field">
                        <span>(f.0.as_str()) if !f.2.is_empty() { <small>(format!(" {}", f.2))</small> }</span>
                        <input type=(if f.3 { "number" } else { "text" }) value=(f.1.as_str()) @change=$(async |e: Event| {
                            let r = layout_op("set".to_owned(), i, f.0.clone(), e.target.value).await;
                            if r.is_ok() { rev.set(r.unwrap()); status.set("saved".to_owned()); } else { status.set(r.unwrap_err()); }
                        })>
                    </label>
                }
            </div>
        </li>
    })
}

// ---------- publish ----------

#[page("./publish")]
async fn publish(cx: &Cx) -> Result<impl View> {
    let a = app(cx);
    let cfg = a.publish.clone().ok_or_else(not_found)?;
    let built = a.preview.rebuild_if_stale().await;
    let first_rev = built.rev;
    let rev = signal(cx, move || first_rev);
    let ran = signal(cx, || 0u64);
    let report = signal(cx, String::new);
    let busy = signal(cx, || false);
    let today = jiff::Zoned::now().date().to_string();
    let message = signal(cx, move || format!("publish {today}"));
    let target = match &cfg.deploy {
        Some(d) => format!("then: {}", d.describe()),
        None => "no [publish.deploy]: publishing stops at the commit".to_owned(),
    };
    Ok(view! {
        <div class="desk">
            side(here: "publish".to_owned(), current: String::new(), rev: rev.clone())
            <section class="pane edit flow publish">
                <ol class="steps">
                    <li class="now">"changes"</li>
                    <li class="now">"check"</li>
                    <li class="now">"publish"</li>
                </ol>
                <h2 class="flow-q">"what's going out" <small>(cfg.author.as_str())</small></h2>
                changes_view(rev: $(rev.get()))
                <h2 class="flow-q">"is it clean?"</h2>
                <button class="go ghosty" @click=$(|_e| ran.set(ran.get() + 1u64))>"run the check"</button>
                check_view(ran: $(ran.get()))
                <h2 class="flow-q">"send it" <small>(target)</small></h2>
                <div class="name">
                    <input class="big" :value=$(message.get()) @input=$(|e: Event| message.set(e.target.value))>
                    <button class="go" :disabled=$(busy.get()) @click=$(async |_e| {
                        busy.set(true);
                        report.set("checking, committing, deploying…".to_owned());
                        let r = do_publish(message.get()).await;
                        report.set(r);
                        rev.set(rev.get() + 1u64);
                        busy.set(false);
                    })>"publish →"</button>
                    <pre class="report">$(report.get())</pre>
                </div>
            </section>
            <section class="pane preview">
                <iframe id="preview" src="/preview/" title="preview"></iframe>
                <span id="rev" hidden=(true) :data-rev=$(rev.get())></span>
            </section>
        </div>
    })
}

#[shard]
async fn changes_view(cx: &Cx, rev: u64) -> Result<impl View> {
    let _ = rev;
    let site_root = app(cx).site.root.clone();
    let held = crate::publish::held_back(&app(cx).site);
    let (out, local) = crate::publish::split(crate::publish::changes(&site_root).await.unwrap_or_default(), &held);
    let mut rows: Vec<(String, String, Vec<(String, &'static str)>)> = Vec::new();
    for c in &out {
        let d = crate::publish::diff(&site_root, c).await;
        let lines = d
            .lines()
            .map(|l| {
                let k = if l.starts_with("@@") { "hunk" } else if l.starts_with('+') { "add" } else if l.starts_with('-') { "del" } else { "" };
                (l.to_owned(), k)
            })
            .collect();
        let code = if c.code == "??" { "new".to_owned() } else { c.code.trim().to_lowercase() };
        rows.push((code, c.path.clone(), lines));
    }
    let drafts: Vec<String> = local.iter().map(|c| c.path.clone()).collect();
    Ok(view! {
        if rows.is_empty() {
            <p class="quiet">"nothing confirmed has changed: publish would only redeploy what's already committed"</p>
        } else {
            <div class="changes">
                #[key(r.1.clone())]
                for r in rows.iter() {
                    <details>
                        <summary><i class=(format!("code c-{}", r.0))>(r.0.as_str())</i> (r.1.as_str())</summary>
                        <pre class="diff">
                            for l in r.2.iter() { <span class=(l.1)>(l.0.as_str()) "\n"</span> }
                        </pre>
                    </details>
                }
            </div>
        }
        if !drafts.is_empty() {
            <div class="held">
                <p class="quiet">"staying here: drafts aren't committed or published until you set them ready"</p>
                <ul>
                    for d in drafts.iter() { <li><i class="code">"draft"</i> (d.as_str())</li> }
                </ul>
            </div>
        }
    })
}

#[shard]
async fn check_view(cx: &Cx, ran: u64) -> Result<impl View> {
    let a = app(cx);
    let cfg = a.publish.clone().ok_or_else(not_found)?;
    if ran == 0 {
        return Ok(view! { <p class="quiet">"The site's own check builds it and looks for anything private. Publishing runs it again either way."</p> }.boxed());
    }
    let site_root = a.site.root.clone();
    let c = match crate::publish::check(&site_root, &cfg).await {
        Ok(c) => c,
        Err(e) => return Ok(view! { <p class="msg">(e.to_string())</p> }.boxed()),
    };
    let map = page_map(cx);
    let file_for = |url: &str| map.lines().find_map(|l| l.split_once('\t').filter(|(u, _)| *u == url).map(|(_, f)| f.to_owned()));
    let rows: Vec<(String, String, String, Option<String>)> = c
        .findings
        .iter()
        .map(|f| {
            let at = f.file.clone().map(|x| format!("{x}{}", f.line.map(|n| format!(":{n}")).unwrap_or_default())).unwrap_or_default();
            let jump = f.file.as_deref().map(crate::publish::url_of).and_then(|u| file_for(&u));
            (f.label.clone(), at, f.text.clone(), jump)
        })
        .collect();
    let summary = if c.passed {
        let out = site_root.join(&cfg.output);
        let (files, bytes) = walkdir::WalkDir::new(&out).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).fold((0u64, 0u64), |(n, b), e| (n + 1, b + e.metadata().map(|m| m.len()).unwrap_or(0)));
        format!("clean · {files} files · {} KiB", bytes / 1024)
    } else {
        format!("{} finding(s): nothing goes out until they're gone", rows.len().max(1))
    };
    Ok(view! {
        <div class=(if c.passed { "check ok" } else { "check bad" })>
            <p class="verdict">(summary)</p>
            if !rows.is_empty() {
                <ul class="findings">
                    for r in rows.iter() {
                        <li>
                            <i class="code">(r.0.as_str())</i>
                            match &r.3 {
                                Some(f) => { <a href=(format!("/?file={f}"))>(r.1.as_str())</a> }
                                None => { <span>(r.1.as_str())</span> }
                            }
                            <code>(r.2.as_str())</code>
                        </li>
                    }
                </ul>
            }
            <details><summary>"script output"</summary><pre class="report">(c.output.clone())</pre></details>
        </div>
    }.boxed())
}

/// Check, commit, deploy, verify. Returns a report; refuses at the first thing that's wrong.
#[procedure]
async fn do_publish(cx: &Cx, message: String) -> Result<String> {
    let a = app(cx);
    let Some(cfg) = a.publish.clone() else { return Ok("publishing isn't configured".to_owned()) };
    let Ok(_p) = a.publishing.try_lock() else { return Ok("already publishing".to_owned()) };
    let _w = a.write_lock().await;
    let site_root = a.site.root.clone();
    let mut log = Vec::new();
    let c = match crate::publish::check(&site_root, &cfg).await {
        Ok(c) => c,
        Err(e) => return Ok(format!("check didn't run: {e}")),
    };
    if !c.passed {
        return Ok(format!("REFUSED: the check failed, nothing committed or sent.\n\n{}", c.output));
    }
    log.push("check: clean".to_owned());
    let held = crate::publish::held_back(&a.site);
    let (out_changes, local) = match crate::publish::changes(&site_root).await {
        Ok(c) => crate::publish::split(c, &held),
        Err(e) => return Ok(format!("git: {e}")),
    };
    let paths: Vec<String> = out_changes.into_iter().map(|c| c.path).collect();
    if !local.is_empty() {
        log.push(format!("left alone (drafts): {}", local.len()));
    }
    match crate::publish::commit(&site_root, &cfg, &message, &paths).await {
        Ok(Some(h)) => log.push(format!("commit {h} as {}", cfg.author)),
        Ok(None) => log.push("commit: nothing new".to_owned()),
        Err(e) => {
            log.push(format!("commit failed: {e}"));
            return Ok(log.join("\n"));
        }
    }
    let Some(d) = cfg.deploy.clone() else {
        log.push("no [publish.deploy] configured: stopped after the commit".to_owned());
        return Ok(log.join("\n"));
    };
    log.push(format!("deploy: {}", d.describe()));
    match crate::publish::deploy(&site_root, &d).await {
        Ok((ok, out)) => {
            log.extend(out.lines().map(|l| format!("  {l}")));
            log.push(if ok { "deployed".to_owned() } else { "DEPLOY FAILED (the commit stands; fix and publish again)".to_owned() });
        }
        Err(e) => log.push(format!("deploy didn't run: {e:#}")),
    }
    Ok(log.join("\n"))
}
