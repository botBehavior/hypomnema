// hypomnema desk: the few things that need plain browser JS.
// Keyboard: Ctrl/Cmd+K find · Ctrl/Cmd+S save · "[[" in the body opens the link picker.
(() => {
  const $ = (s) => document.querySelector(s);

  // Insert text at the body's caret (or over its selection) and tell the runtime it changed.
  window.hypoInsert = (text) => {
    const t = $("textarea.body");
    if (!t) return;
    const start = t.selectionStart, end = t.selectionEnd;
    t.focus();
    t.setRangeText(text, start, end, "end");
    t.dispatchEvent(new Event("input", { bubbles: true }));
  };

  document.addEventListener("keydown", (e) => {
    const mod = e.ctrlKey || e.metaKey;
    if (mod && e.key.toLowerCase() === "k") { e.preventDefault(); $(".finder input")?.focus(); }
    if (mod && e.key.toLowerCase() === "s") { e.preventDefault(); $(".bar .save")?.click(); }
    if (e.key === "Escape" && document.activeElement?.closest(".linker")) { $("textarea.body")?.focus(); }
    if (e.key === "Enter" && document.activeElement?.matches(".name input")) { e.preventDefault(); $(".name .go")?.click(); }
    if (e.key === "Enter" && document.activeElement?.matches(".linker input")) {
      e.preventDefault(); $(".linker .hits button")?.click();
    }
  });

  // "[[" typed in the body: remove it and jump to the link picker. The caret stays put.
  document.addEventListener("input", (e) => {
    const t = e.target;
    if (!t.matches?.("textarea.body") || e.inputType !== "insertText" || e.data !== "[") return;
    const i = t.selectionStart;
    if (t.value.slice(i - 2, i) === "[[") {
      t.setRangeText("", i - 2, i, "end");
      t.dispatchEvent(new Event("input", { bubbles: true }));
      $(".linker input")?.focus();
    }
  });

  // Tags: ghost-complete the term being typed with the best fuzzy match; → (at the end) accepts.
  const fuzzy = (hay, needle) => { let i = 0; for (const c of hay) if (c === needle[i]) i++; return i === needle.length; };
  const best = (input) => {
    const v = input.value, cut = v.lastIndexOf(",") + 1;
    const typed = v.slice(cut).trimStart(), last = typed.toLowerCase();
    if (!last) return null;
    const have = v.slice(0, cut).split(",").map((t) => t.trim().toLowerCase());
    const terms = (input.dataset.terms || "").split("\n").filter((t) => t && !have.includes(t.toLowerCase()));
    const t = terms.find((t) => t.toLowerCase().startsWith(last)) || terms.find((t) => fuzzy(t.toLowerCase(), last.replace(/\s/g, "")));
    if (!t || t.toLowerCase() === last) return null;
    return { value: (cut ? v.slice(0, cut).trimEnd() + " " : "") + t + ", ", rest: t.toLowerCase().startsWith(last) ? t.slice(typed.length) : "  → " + t };
  };
  const ghost = (input) => {
    const g = input.parentElement?.querySelector(".ghost");
    if (!g) return;
    g.textContent = "";
    const b = best(input);
    if (!b || input.selectionEnd !== input.value.length) return;
    const typed = document.createElement("span"); typed.className = "typed"; typed.textContent = input.value;
    const rest = document.createElement("span"); rest.textContent = b.rest;
    g.append(typed, rest);
  };
  document.addEventListener("input", (e) => { if (e.target.matches?.(".term-input")) ghost(e.target); });
  document.addEventListener("focusin", (e) => { if (e.target.matches?.(".term-input")) ghost(e.target); });
  document.addEventListener("focusout", (e) => { if (e.target.matches?.(".term-input")) e.target.parentElement.querySelector(".ghost").textContent = ""; });
  document.addEventListener("keydown", (e) => {
    const t = e.target;
    if (!t.matches?.(".term-input") || (e.key !== "ArrowRight" && e.key !== "Tab") || t.selectionEnd !== t.value.length) return;
    const b = best(t);
    if (!b) return;
    e.preventDefault();
    t.value = b.value;
    t.dispatchEvent(new Event("input", { bubbles: true }));
    t.dispatchEvent(new Event("change", { bubbles: true }));
  });

  // Unsaved body: ask before leaving.
  window.addEventListener("beforeunload", (e) => {
    if ($(".dirty")?.textContent.trim()) { e.preventDefault(); e.returnValue = ""; }
  });

  // Reload the preview in place when the revision changes, keeping its scroll position.
  const watch = () => {
    const rev = $("#rev"), frame = $("#preview");
    if (!rev || !frame) return;
    new MutationObserver(() => {
      let y = 0;
      try { y = frame.contentWindow.scrollY; } catch (_) {}
      frame.addEventListener("load", () => { try { frame.contentWindow.scrollTo(0, y); } catch (_) {} }, { once: true });
      try { frame.contentWindow.location.reload(); } catch (_) { frame.src = frame.src; }
    }).observe(rev, { attributes: true, attributeFilter: ["data-rev"] });
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", watch); else watch();

  // Live: when the site changes on disk (from here or anywhere else), reload the preview in place.
  // A change from outside the desk also refreshes the desk itself, unless you're in the middle of
  // something: then it says so instead of pulling the page out from under you.
  const reloadFrame = () => {
    const frame = $("#preview");
    if (!frame) return;
    let y = 0;
    try { y = frame.contentWindow.scrollY; } catch (_) {}
    frame.addEventListener("load", () => { try { frame.contentWindow.scrollTo(0, y); } catch (_) {} }, { once: true });
    try { frame.contentWindow.location.reload(); } catch (_) { frame.src = frame.src; }
  };
  const busy = () =>
    !!$(".dirty")?.textContent.trim() || !!document.activeElement?.matches?.("input, textarea, select") || !!$(".go:disabled");
  let pending = false;
  const outside = () => {
    if (!busy()) { location.reload(); return; }
    pending = true;
    const d = $(".dirty");
    if (d && !d.textContent.trim()) d.textContent = "changed on disk";
  };
  // Once you're no longer busy, catch up.
  document.addEventListener("focusout", () => setTimeout(() => { if (pending && !busy()) location.reload(); }, 300));
  (async () => {
    let gen = null;
    for (;;) {
      try {
        const t = await (await fetch("/_live" + (gen === null ? "" : "?since=" + gen), { cache: "no-store" })).text();
        const [g, ext] = t.trim().split(" ");
        if (gen !== null && +g > gen) { reloadFrame(); if (ext === "1") outside(); }
        gen = +g;
      } catch (_) { await new Promise((r) => setTimeout(r, 2000)); }
    }
  })();

  // The preview frame only shows site pages. Anything else (the atom feed, an image, an
  // outside link) opens in a new tab, so the frame never gets stranded on raw XML.
  const guardFrame = () => {
    const frame = $("#preview");
    if (!frame) return;
    frame.addEventListener("load", () => {
      let doc;
      try { doc = frame.contentDocument; } catch (_) { return; }
      if (!doc) return;
      if (doc.contentType !== "text/html") {
        window.open(frame.contentWindow.location.href, "_blank", "noopener");
        frame.contentWindow.history.back();
        return;
      }
      // Follow the preview: if it now shows a different page, open that page's file.
      const here = new URLSearchParams(location.search).get("file");
      const at = frame.contentWindow.location.pathname.replace(/^\/preview/, "") || "/";
      const map = new Map((frame.dataset.pages || "").split("\n").filter(Boolean).map((l) => l.split("\t")));
      const file = map.get(at);
      if ($(".pane.edit:not(.design)") && file && file !== here) {
        location.assign("/?file=" + encodeURIComponent(file));
        return;
      }
      doc.addEventListener("click", (e) => {
        const a = e.target.closest?.("a[href]");
        if (!a) return;
        const u = new URL(a.href, doc.baseURI);
        const inside = u.origin === location.origin && u.pathname.startsWith("/preview");
        if (!inside || /\.(xml|json|txt|png|jpe?g|webp|gif|svg|pdf|woff2?)$/i.test(u.pathname)) {
          e.preventDefault();
          window.open(u.href, "_blank", "noopener");
        }
      });
    });
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", guardFrame); else guardFrame();
})();

// Design: show a token change in the preview immediately, before it's saved and rebuilt.
window.hypoToken = (name, value) => {
  try { document.querySelector("#preview").contentDocument.documentElement.style.setProperty("--" + name, value); } catch (_) {}
};
