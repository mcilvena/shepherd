// Shepherd panel: see what `shepherd` manages, browse the herdr.dev gallery, and install with an
// audit first.
//
// Everything goes through the `shepherd` CLI (`status`, `browse`, `inspect`, `install`), so the
// same policy applies as in a terminal: your organization's allowlist, shipped-asset protection,
// checksums and the lockfile. The panel adds two safety rules of its own:
//   * the Install button only exists after the audit has loaded, and the install is pinned to the
//     exact commit that was audited (`--ref <sha>`);
//   * the audit, with every capability and where it happens, is on screen right above the button.
// Keybindings are never merged from here (`--no-keys`); use the terminal to review those.
//
// NOTHING INSTALLS UNLESS YOU CLICK "Install". Opening a package only runs `shepherd inspect`
// (read-only). The one `shepherd install` call lives in `install()`, which is reached only from the
// Install button's click handler; a test in the repo fails if that ever changes.

import { View, div } from "gpui-kit";
import { v_flex, h_flex, InputState, Input } from "gpui-base";
import { exec, theme, checking, props } from "herdr";

const REFRESH_MS = 60_000;
const SEARCH_DEBOUNCE_MS = 300;
const RISKY = new Set(["exec", "herdr_core", "network_fetch", "helper_script"]);
// How a mod opens, from the `launch` data shepherd reads out of its mod.json.
// The text and the prompt are built only from fixed words plus two validated fields (the package
// name and `place`), never from package-supplied prose, so a package cannot write into a prompt the
// user is about to paste into their agent.
function openingInfo(audit) {
  if (audit.kind !== "mod" || !NAME_RE.test(audit.name)) return null;
  const m = (audit.launch ?? []).find((l) => l.name === audit.name) ?? (audit.launch ?? [])[0];
  if (!m) return null;
  const name = audit.name;
  const place = ["right", "left", "top", "bottom"].includes(m.place) ? m.place : null;
  const read = "Read ~/.config/herdr-app/AGENTS.md first.";
  if (place) {
    return {
      text: `Appears on its own, docked on the ${place} of Herdr.`,
      promptLabel: "If you can't see it",
      prompt: `I installed the Herdr mod "${name}" with Shepherd. Its mod.json says it appears docked on the ${place}, but I can't see it. ${read} Run \`herdr-app status\` and look for load errors, then tell me why it isn't showing. Do not change my layout or any files until I agree.`,
    };
  }
  if (m.overlay || m.palette_opens_mod) {
    const title = (m.palette ?? [])[0];
    return {
      text: title ? `Opens as a popup. Open the command palette and search for “${title}”.` : "Opens as a popup from the command palette.",
    };
  }
  if (m.link_handlers) return { text: "Opens links or files you click in a terminal. There is nothing to open by hand." };
  return {
    text: "Does not open on its own: it needs a block in your layout, or another mod that opens it. Its palette commands only work while it is on screen.",
    promptLabel: "Ask your agent to add it to your layout",
    prompt: `I installed the Herdr mod "${name}" with Shepherd. Its mod.json says place "none", so it only appears if a layout has a block for it. ${read} Find my active layout (\`herdr-app status\` names it; if it is a shipped layout, clone it first with layout.clone) and suggest where a block with content.mod = "${name}" would fit. If the mod's main.js says another mod opens it instead (a companion), tell me which one rather than adding a block. After I agree: back up the layout file, add only that block, change nothing else, and tell me how to undo it.`,
  };
}

const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const SPEC_RE = /^[A-Za-z0-9][A-Za-z0-9._\-:/@+~]{0,299}$/;
const SHA_RE = /^[0-9a-f]{7,64}$/;

const DEMO_STATUS = {
  total_packages: 3,
  clean_packages: 1,
  drifted_packages: 1,
  updates_available: 1,
  packages: [
    { name: "pasture", installed_as: "pasture", kind: "layout", commit_sha: "0ec9676", clean: true, upstream_status: "up_to_date", modified_count: 0, missing_count: 0 },
    { name: "better-changes", installed_as: "better-changes", kind: "mod", commit_sha: "35425e6", clean: true, upstream_status: "update_available", modified_count: 0, missing_count: 0 },
    { name: "my-panel", installed_as: "my-panel", kind: "mod", commit_sha: "a1b2c3d", clean: false, upstream_status: "ad_hoc", modified_count: 2, missing_count: 0 },
  ],
};

const DEMO_BROWSE = {
  total_matches: 413,
  hidden_by_policy: 0,
  results: [
    { name: "Agenttrail", kind: "mod", owner: "sodiumsun", stars: 1096, blurb: "Map, drawn natively beside your agents: the project as cards with connectors.", spec: "herdr.dev/mods/sodiumsun/agenttrail--herdr--agenttrail" },
    { name: "Pasture", kind: "layout", owner: "herdrdev", stars: 120, blurb: "Agents are sheep in a meadow; finished ones sleep.", spec: "herdr.dev/layouts/herdrdev/pasture" },
  ],
};

const DEMO_AUDIT = {
  name: "better-changes",
  kind: "mod",
  repo: "munza/herdr-mods",
  commit_sha: "35425e69d48523e8d90cfb7611524b0af8827e24",
  recipe_summary: "A Git panel that looks like part of Herdr: Changes and Commits tabs, a commit box, and diffs.",
  error_count: 0,
  issues: [],
  capabilities: ["exec", "filesystem"],
  launch: [{ name: "better-changes", place: "none", overlay: false, palette_opens_mod: false, palette: ["Git: Refresh"], link_handlers: false }],
  findings: [
    { kind: "exec", file: "better-changes/mods/better-changes/git/repository.js", line: 63, detail: "invokes `exec()`" },
    { kind: "filesystem", file: "better-changes/mods/better-changes/file-icons.js", line: 48, detail: "invokes `readTextFile()`" },
  ],
};

const short = (sha) => String(sha ?? "").slice(0, 7);
const fmtStars = (n) => (n >= 1000 ? `${(n / 1000).toFixed(n >= 10000 ? 0 : 1)}k` : String(n ?? 0));

export default class ShepherdPanel extends View {
  init(_props, cx) {
    this.tab = "installed"; // "installed" | "browse"
    this.report = null;
    this.error = null;
    this.loading = false;

    this.kind = "all"; // browse filter: "all" | "layout" | "mod"
    this.browse = null;
    this.browseError = null;
    this.browsing = false;
    this.searchSeq = 0;

    this.copied = null; // the prompt text last copied, to show "Copied"
    this.removal = null; // { name, stage: "confirm"|"removing"|"error", error }
    this.detail = null; // { spec, title, stage, audit, error, result }
    this.search = null;

    if (checking()) {
      // `herdr-app check` renders with no host; keep the state objects out of it.
      return;
    }

    this.search = InputState.new({ placeholder: "Search the gallery, or paste herdr.dev/… or owner/repo" });
    this.search.on("change", (_e, cx) => this.scheduleSearch(cx));
    this.search.on("submit", (_e, cx) => this.runSearch(cx));

    const demo = props()?.demo;
    if (demo) {
      this.report = DEMO_STATUS;
      this.browse = DEMO_BROWSE;
      if (props()?.view === "browse") this.tab = "browse";
      if (props()?.view === "done") {
        this.tab = "browse";
        this.detail = { spec: DEMO_BROWSE.results[0].spec, title: "better-changes", stage: "done", audit: DEMO_AUDIT, result: {} };
      }
      if (props()?.view === "detail") {
        this.tab = "browse";
        this.detail = { spec: DEMO_BROWSE.results[0].spec, title: "better-changes", stage: "audit", audit: DEMO_AUDIT };
      }
      return;
    }
    cx.timer.every(REFRESH_MS, (cx) => this.refresh(cx));
    this.refresh(cx);
  }

  // ---- running shepherd -------------------------------------------------------------------

  async shepherd(args, timeout = 30_000) {
    const r = await exec("shepherd", args, { timeout });
    return r;
  }

  failure(r) {
    const text = (r.stderr || r.stdout || "").trim();
    return text.split("\n").filter(Boolean).pop() || `shepherd exited with ${r.code}`;
  }

  refresh(cx) {
    if (this.loading) return;
    this.loading = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await this.shepherd(["status", "--json"], 20_000);
        if (r.code !== 0 && !r.stdout.trim()) {
          this.error = this.failure(r);
        } else {
          this.report = JSON.parse(r.stdout);
          this.error = null;
        }
      } catch (e) {
        this.error = String(e);
        this.report = null;
      }
      this.loading = false;
      cx.notify();
    });
  }

  // ---- browse ------------------------------------------------------------------------------

  query() {
    return (this.search?.value() ?? "").trim();
  }

  looksLikeSpec(q) {
    return /^(https?:\/\/)?herdr\.dev\//.test(q) || /^[\w.-]+\/[\w.-]+(:[\w.-]+)?$/.test(q);
  }

  specFromQuery(q) {
    return q.replace(/^https?:\/\//, "").replace(/\/+$/, "");
  }

  scheduleSearch(cx) {
    const seq = ++this.searchSeq;
    cx.timer.after(SEARCH_DEBOUNCE_MS, (cx) => {
      if (seq === this.searchSeq) this.runSearch(cx);
    });
    cx.notify();
  }

  runSearch(cx) {
    const seq = ++this.searchSeq;
    const q = this.query();
    if (this.looksLikeSpec(q)) {
      this.browse = null;
      this.browseError = null;
      cx.notify();
      return;
    }
    this.browsing = true;
    cx.notify();
    const args = ["browse", "--json", "--limit", "25"];
    if (this.kind !== "all") args.push("--kind", this.kind);
    if (q) args.push("--", q);
    cx.spawn(async (cx) => {
      try {
        const r = await this.shepherd(args, 70_000);
        if (seq === this.searchSeq) {
          if (r.code !== 0) {
            this.browseError = this.failure(r);
          } else {
            this.browse = JSON.parse(r.stdout);
            this.browseError = null;
          }
        }
      } catch (e) {
        if (seq === this.searchSeq) this.browseError = String(e);
      }
      if (seq === this.searchSeq) this.browsing = false;
      cx.notify();
    });
  }

  openBrowse(cx) {
    this.tab = "browse";
    this.detail = null;
    if (!this.browse && !this.browsing) this.runSearch(cx);
    cx.notify();
  }

  // ---- audit + install ---------------------------------------------------------------------

  openDetail(spec, title, cx) {
    if (!SPEC_RE.test(spec)) {
      this.browseError = "That does not look like a package name or herdr.dev link.";
      cx.notify();
      return;
    }
    this.detail = { spec, title, stage: "auditing", audit: null, error: null, result: null, explain: null };
    cx.notify();
    cx.spawn(async (cx) => {
      const d = this.detail;
      try {
        const r = await this.shepherd(["inspect", "--json", spec], 90_000);
        if (this.detail !== d) return;
        if (r.code !== 0) {
          d.stage = "error";
          d.failedStep = "audit";
          d.error = this.failure(r);
        } else {
          d.audit = JSON.parse(r.stdout);
          d.stage = "audit";
        }
      } catch (e) {
        if (this.detail === d) {
          d.stage = "error";
          d.failedStep = "audit";
          d.error = String(e);
        }
      }
      cx.notify();
    });
  }

  install(cx) {
    const d = this.detail;
    if (!d || d.stage !== "audit" || !d.audit || d.audit.error_count > 0) return;
    const sha = d.audit.commit_sha;
    if (!SHA_RE.test(sha) || !SPEC_RE.test(d.spec)) return;
    d.stage = "installing";
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        // Pinned to the audited commit; keybindings are never merged from the panel.
        const r = await this.shepherd(["install", "--json", "--yes", "--no-keys", "--ref", sha, d.spec], 180_000);
        if (this.detail !== d) return;
        if (r.code !== 0) {
          d.stage = "error";
          d.failedStep = "install";
          d.error = this.failure(r);
        } else {
          d.result = JSON.parse(r.stdout);
          d.stage = "done";
          this.refresh(cx);
        }
      } catch (e) {
        if (this.detail === d) {
          d.stage = "error";
          d.failedStep = "install";
          d.error = String(e);
        }
      }
      cx.notify();
    });
  }

  // Removal runs only from the confirm button in the row (see installedRow). Packages with local
  // edits are never offered here: deleting those needs `--force`, which stays a terminal decision.
  // Ask the user's own local agent (the `explain_command` they set) to explain the audit. Only the
  // Explain button calls this; it never runs on its own, and it installs nothing.
  explain(cx) {
    const d = this.detail;
    if (!d || d.stage !== "audit" || !d.audit || (d.explain && d.explain.state === "running")) return;
    d.explain = { state: "running" };
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await this.shepherd(["inspect", "--explain", "--json", d.spec], 240_000);
        if (this.detail !== d) return;
        if (r.code !== 0) {
          d.explain = { state: "error", error: this.failure(r) };
        } else {
          const rep = JSON.parse(r.stdout);
          if (rep.commit_sha !== d.audit.commit_sha) {
            d.explain = { state: "error", error: "The package changed since it was audited. Go back and audit it again." };
          } else if (rep.explanation && typeof rep.explanation.text === "string") {
            d.explain = { state: "done", text: rep.explanation.text, agent: String(rep.explanation.command ?? "your agent"), cached: rep.explanation.cached === true };
          } else {
            d.explain = { state: "error", error: String(rep.explain_error ?? "The agent returned nothing.") };
          }
        }
      } catch (e) {
        if (this.detail === d) d.explain = { state: "error", error: String(e) };
      }
      cx.notify();
    });
  }

  explainBox(t, d) {
    const ex = d.explain;
    if (!ex) {
      return v_flex().gap(4)
        .child(this.button(t, "do-explain", "Explain in plain language", (cx) => this.explain(cx)))
        .child(div().text_size(12).text_color(t.muted)
          .child("Sends short excerpts of this package's code to the agent you set as explain_command. Off until you set one."));
    }
    if (ex.state === "running") {
      return div().text_size(12).text_color(t.muted).child("Asking your agent… this can take up to a minute.");
    }
    if (ex.state === "error") {
      return v_flex().gap(4)
        .child(div().text_size(12).text_color(t.muted).child(`Could not explain: ${ex.error}`))
        .child(this.button(t, "retry-explain", "Try again", (cx) => { d.explain = null; cx.notify(); }));
    }
    return v_flex().gap(4).p(10).rounded(6).border(1).border_color(t.border)
      .child(div().text_size(12).font_semibold().text_color(t.foreground)
        .child(`Explained by ${ex.agent}${ex.cached ? " (cached)" : ""}`))
      .child(div().text_size(12).text_color(t.muted).child("AI-written and can be wrong. The findings in this view are what the scanner saw."))
      .children(ex.text.split("\n").map((line) => div().text_size(12).text_color(t.foreground).child(line === "" ? " " : line)));
  }

  remove(cx) {
    const rm = this.removal;
    if (!rm || rm.stage !== "confirm" || !NAME_RE.test(rm.name)) return;
    rm.stage = "removing";
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await this.shepherd(["remove", "--json", rm.name], 60_000);
        if (r.code !== 0) {
          rm.stage = "error";
          rm.error = this.failure(r);
        } else {
          if (this.removal === rm) this.removal = null;
          this.refresh(cx);
        }
      } catch (e) {
        rm.stage = "error";
        rm.error = String(e);
      }
      cx.notify();
    });
  }

  // A suggested prompt to paste into an agent. Copying only writes the clipboard.
  promptBox(t, info) {
    const copied = this.copied === info.prompt;
    return v_flex().gap(6).p(10).rounded(6).border(1).border_color(t.border)
      .child(div().text_size(12).font_semibold().text_color(t.foreground).child(info.promptLabel))
      .child(div().text_size(12).text_color(t.muted).child(info.prompt))
      .child(h_flex().child(this.button(t, "copy-prompt", copied ? "Copied ✓" : "Copy prompt",
        (cx) => { cx.write_to_clipboard(info.prompt); this.copied = info.prompt; cx.notify(); })));
  }

  // ---- UI pieces ---------------------------------------------------------------------------

  badge(t, text, color) {
    return div().px(6).rounded(4).text_size(11).text_color(color).border(1).border_color(color).child(text);
  }

  button(t, id, label, onClick, opts = {}) {
    const enabled = opts.enabled !== false;
    return div().id(id).px(10).py(5).rounded(4).text_size(12)
      .text_color(opts.primary && enabled ? t.background : t.foreground)
      .when(opts.primary && enabled, (el) => el.bg(t.accent))
      .when(!opts.primary || !enabled, (el) => el.border(1).border_color(t.border))
      .when(!enabled, (el) => el.opacity(0.45))
      .when(enabled, (el) => el.cursor_pointer().on_click((_e, cx) => onClick(cx)))
      .child(label);
  }

  // A framed text field, so it reads as something you can type into.
  field(t, input) {
    return div().px(8).rounded(6).border(1).border_color(t.border).bg(t.background).child(input);
  }

  tabButton(t, id, label, active, onClick) {
    return div().id(id).px(10).py(4).rounded(4).text_size(12).cursor_pointer()
      .text_color(active ? t.foreground : t.muted)
      .when(active, (el) => el.bg(t.raised))
      .hover((s) => s.bg(t.hover))
      .on_click((_e, cx) => onClick(cx))
      .child(label);
  }

  capColor(t, cap) {
    return RISKY.has(cap) ? t.blocked : t.accent;
  }

  installedRow(t, p) {
    const badges = [];
    if (!p.clean) {
      const n = (p.modified_count ?? 0) + (p.missing_count ?? 0);
      badges.push(this.badge(t, n > 0 ? `edited (${n})` : "drifted", t.blocked));
    }
    if (p.upstream_status === "update_available") badges.push(this.badge(t, "update available", t.accent));
    if (p.upstream_status === "pinned") badges.push(this.badge(t, "pinned", t.muted));
    if (p.clean && badges.length === 0) badges.push(this.badge(t, "clean", t.done));

    const rm = this.removal && this.removal.name === p.installed_as ? this.removal : null;
    if (rm) return this.removeConfirmRow(t, p, rm);

    const removable = p.clean && NAME_RE.test(p.installed_as);
    return h_flex().id(`pkg-${p.installed_as}`).px(12).py(6).gap(8).items_center().justify_between()
      .hover((s) => s.bg(t.raised))
      .child(
        v_flex().gap(2).flex_1()
          .child(div().text_color(t.foreground).truncate().child(p.installed_as))
          .child(div().text_size(12).text_color(t.muted).child(`${p.kind} · ${short(p.commit_sha)}`)),
      )
      .child(h_flex().gap(8).items_center().children(badges)
        .when(removable, (el) => el.child(
          div().id(`ask-remove-${p.installed_as}`).px(6).py(3).rounded(4).text_size(12).text_color(t.muted)
            .cursor_pointer().hover((s) => s.text_color(t.blocked))
            .on_click((_e, cx) => { this.removal = { name: p.installed_as, stage: "confirm" }; cx.notify(); })
            .child("Remove"))));
  }

  removeConfirmRow(t, p, rm) {
    return v_flex().id(`pkg-${p.installed_as}`).px(12).py(8).gap(8).bg(t.raised)
      .child(div().text_color(t.foreground).child(`Remove ${p.installed_as}?`))
      .child(div().text_size(12).text_color(t.muted).child(
        rm.stage === "error"
          ? `Could not remove it: ${rm.error}`
          : "This deletes the files Shepherd installed. Your other packages are not touched."))
      .child(h_flex().gap(8)
        .child(this.button(t, "do-remove", rm.stage === "removing" ? "Removing…" : `Remove ${p.installed_as}`,
          (cx) => this.remove(cx), { enabled: rm.stage === "confirm" }))
        .child(this.button(t, "cancel-remove", "Cancel",
          (cx) => { this.removal = null; cx.notify(); }, { enabled: rm.stage !== "removing" })));
  }

  browseRow(t, c) {
    return v_flex().id(`gal-${c.spec}`).px(12).py(7).gap(3).cursor_pointer()
      .hover((s) => s.bg(t.raised))
      .on_click((_e, cx) => this.openDetail(c.spec, c.name, cx))
      .child(
        h_flex().gap(8).items_center().justify_between()
          .child(div().text_color(t.foreground).truncate().flex_1().child(c.name))
          .child(h_flex().gap(6).items_center()
            .child(this.badge(t, c.kind, t.muted))
            .child(div().text_size(12).text_color(t.muted).child(`★ ${fmtStars(c.stars)}`))),
      )
      .child(div().text_size(12).text_color(t.muted).truncate().child(c.blurb ? `${c.owner} · ${c.blurb}` : c.owner));
  }

  // ---- screens -----------------------------------------------------------------------------

  installedBody(t) {
    const r = this.report;
    if (this.error) {
      return v_flex().p(12).gap(6)
        .child(div().text_color(t.blocked).child("Could not run shepherd"))
        .child(div().text_size(12).text_color(t.muted).child(this.error))
        .child(div().text_size(12).text_color(t.muted).child("Install it from github.com/mcilvena/shepherd and make sure it is on your PATH."));
    }
    if (!r) return div().p(12).text_color(t.muted).child("Loading…");
    if (r.packages.length === 0) {
      return v_flex().p(12).gap(8)
        .child(div().text_color(t.foreground).child("Nothing installed with Shepherd yet"))
        .child(this.button(t, "go-browse", "Browse the gallery", (cx) => this.openBrowse(cx), { primary: true }));
    }
    return v_flex().id("pkg-list").flex_1().overflow_y_scrollbar().py(4)
      .children(r.packages.map((p) => this.installedRow(t, p)));
  }

  browseBody(t) {
    const q = this.query();
    const kinds = [["all", "All"], ["layout", "Layouts"], ["mod", "Mods"]];
    const controls = v_flex().gap(8).px(12).py(8).border_b(1).border_color(t.border)
      .child(this.field(t, Input.new(this.search).h(32)))
      .child(h_flex().gap(4)
        .children(kinds.map(([k, label]) =>
          this.tabButton(t, `kind-${k}`, label, this.kind === k, (cx) => {
            this.kind = k;
            this.runSearch(cx);
          }))));

    let list;
    if (this.looksLikeSpec(q)) {
      const spec = this.specFromQuery(q);
      list = v_flex().p(12).gap(8)
        .child(div().text_size(12).text_color(t.muted).child("Audit this package before installing:"))
        .child(div().text_color(t.foreground).child(spec))
        .child(this.button(t, "audit-spec", "Audit", (cx) => this.openDetail(spec, spec, cx), { primary: true }));
    } else if (this.browseError) {
      list = v_flex().p(12).gap(6)
        .child(div().text_color(t.blocked).child("Could not search the gallery"))
        .child(div().text_size(12).text_color(t.muted).child(this.browseError));
    } else if (!this.browse) {
      list = div().p(12).text_color(t.muted).child(this.browsing ? "Searching…" : "Type to search the gallery.");
    } else if (this.browse.results.length === 0) {
      list = div().p(12).text_color(t.muted).child("No gallery entries match.");
    } else {
      const b = this.browse;
      const notes = [];
      if (b.total_matches > b.results.length) notes.push(`Showing ${b.results.length} of ${b.total_matches}. Narrow the search to see more.`);
      if (b.hidden_by_policy > 0) notes.push(`${b.hidden_by_policy} entries are hidden by your organization's allowlist.`);
      list = v_flex().id("gallery-list").flex_1().overflow_y_scrollbar().py(4)
        .children(b.results.map((c) => this.browseRow(t, c)))
        .children(notes.map((n) => div().px(12).py(4).text_size(12).text_color(t.muted).child(n)));
    }
    return v_flex().flex_1().child(controls).child(list);
  }

  detailBody(t) {
    const d = this.detail;
    const back = (cx) => { this.detail = null; cx.notify(); };
    const header = h_flex().flex_none().px(12).py(8).gap(10).items_center().border_b(1).border_color(t.border)
      .child(div().id("detail-back").px(6).py(4).rounded(4).text_size(12).text_color(t.muted).cursor_pointer()
        .hover((s) => s.bg(t.hover))
        .on_click((_e, cx) => back(cx))
        .child("← Back"))
      .child(div().font_semibold().text_color(t.foreground).truncate().flex_1().child(d.title));

    let content;
    let bar = null;
    if (d.stage === "auditing") {
      content = v_flex().p(12).gap(6)
        .child(div().text_color(t.foreground).child("Auditing…"))
        .child(div().text_size(12).text_color(t.muted).child("Reading the package to see what it can do. Nothing is being installed."));
    } else if (d.stage === "error") {
      content = this.errorBody(t, d);
    } else if (d.stage === "installing") {
      content = v_flex().p(12).gap(6)
        .child(div().text_color(t.foreground).child(`Installing ${d.audit.name}…`))
        .child(div().text_size(12).text_color(t.muted).child("Pinned to the commit you reviewed."));
    } else if (d.stage === "done") {
      const note = d.result?.keys_skipped
        ? "This package ships keybindings. They were not merged; run `shepherd install` in a terminal to review them."
        : null;
      content = v_flex().p(12).gap(8)
        .child(div().text_color(t.done).font_semibold().child(`Installed ${d.audit.name}`))
        .child(div().text_size(12).text_color(t.muted).child(
          d.audit.kind === "layout"
            ? `Switch to it with: herdr-app do layout.switch --name ${d.audit.name}`
            : (openingInfo(d.audit)?.text ?? "Open it from the command palette, or restart Herdr if it does not appear.")))
        .when(Boolean(openingInfo(d.audit)?.prompt), (el) => el.child(this.promptBox(t, openingInfo(d.audit))))
        .when(Boolean(note), (el) => el.child(div().text_size(12).text_color(t.accent).child(note)))
        .child(h_flex().child(this.button(t, "done-back", "Back to results", back)));
    } else {
      const parts = this.auditParts(t, d);
      content = parts.content;
      bar = parts.bar;
    }
    return v_flex().flex_1().min_h(0)
      .child(header)
      .child(content)
      .when(Boolean(bar), (el) => el.child(bar));
  }

  // Plain-language explanations of what a failure means, with the raw CLI text kept as "Details".
  friendly(raw, step) {
    const r = String(raw ?? "");
    if (/not allowed|allowed_orgs|allowed_repos/i.test(r)) return "Your organization's policy does not allow this source.";
    if (/not found in|contains no packages|no Herdr layout or mod/i.test(r)) return "Shepherd could not find a layout or mod in this entry's repository. The entry may be laid out in a way Shepherd does not support yet.";
    if (/repository not found|could not read|authentication|permission denied|could not resolve|unable to access/i.test(r)) return "Shepherd could not reach the repository. It may be private, renamed or removed, or you may be offline.";
    if (/timed out|timeout/i.test(r)) return "This took too long. Check your connection and try again.";
    if (/already exists|collision|shipped|not overwrit|--as/i.test(r)) return "A package with this name is already installed, or ships with Herdr, so Shepherd will not overwrite it.";
    return step === "install" ? "The install did not complete." : "Shepherd could not audit this package.";
  }

  errorBody(t, d) {
    const auditFailed = d.failedStep !== "install";
    return v_flex().id("error").flex_1().overflow_y_scrollbar().p(12).gap(10)
      .child(v_flex().gap(4)
        .child(div().font_semibold().text_color(t.blocked).child(auditFailed ? "Could not audit this package" : "Install failed"))
        .child(div().text_size(12).text_color(t.muted).child(
          auditFailed ? "Nothing was installed. An audit only reads the package." : "Check Installed to see whether anything was added.")))
      .child(div().text_color(t.foreground).child(this.friendly(d.error, d.failedStep)))
      .child(h_flex().gap(8)
        .child(auditFailed
          ? this.button(t, "retry", "Try again", (cx) => this.openDetail(d.spec, d.title, cx))
          : this.button(t, "back-to-review", "Back to review", (cx) => { d.stage = "audit"; d.error = null; cx.notify(); })))
      .child(v_flex().gap(2)
        .child(div().text_size(12).text_color(t.muted).child("Details"))
        .child(div().text_size(12).text_color(t.muted).child(String(d.error ?? "").replace(/^error:\s*/i, ""))));
  }

  // One line per capability: what it means, in plain words.
  capInfo(cap) {
    return {
      exec: "Runs programs on your computer",
      herdr_core: "Can change Herdr itself (tabs, panes, settings)",
      network_fetch: "Connects to the internet",
      helper_script: "Ships scripts that run outside Herdr",
      filesystem: "Reads or writes files",
    }[cap] ?? cap;
  }

  auditParts(t, d) {
    const a = d.audit;
    const caps = a.capabilities ?? [];
    const blocked = a.error_count > 0;
    const risky = caps.some((c) => RISKY.has(c));
    const all = a.findings ?? [];

    // Findings grouped by capability, riskiest first.
    const order = ["exec", "herdr_core", "helper_script", "network_fetch", "filesystem"];
    const groups = order
      .map((cap) => [cap, all.filter((f) => f.kind === cap)])
      .filter(([, list]) => list.length > 0);

    const riskBox = caps.length === 0
      ? div().p(10).rounded(6).border(1).border_color(t.done).text_size(12).text_color(t.done).child("No special capabilities detected.")
      : v_flex().p(10).gap(6).rounded(6).border(1).border_color(risky ? t.blocked : t.accent)
        .child(div().text_size(12).font_semibold().text_color(risky ? t.blocked : t.accent)
          .child(risky ? "This package can do more than draw a panel" : "This package reads or writes files"))
        .children(caps.map((c) => {
          const n = all.filter((f) => f.kind === c).length;
          return h_flex().gap(8).items_center().justify_between()
            .child(h_flex().gap(6).items_center()
              .child(this.badge(t, c, this.capColor(t, c)))
              .child(div().text_size(12).text_color(t.foreground).child(this.capInfo(c))))
            .child(div().text_size(12).text_color(t.muted).child(n > 0 ? `${n}×` : ""));
        }));

    const content = v_flex().id("audit").flex_1().min_h(0).overflow_y_scrollbar().p(12).gap(12)
      .child(v_flex().gap(2)
        .child(h_flex().gap(6).items_center()
          .child(div().font_semibold().text_color(t.foreground).child(a.name))
          .child(this.badge(t, a.kind, t.muted)))
        .child(div().text_size(12).text_color(t.muted).child(`${a.repo} @ ${short(a.commit_sha)}`)))
      .when(Boolean(a.recipe_summary), (el) => el.child(div().text_size(12).text_color(t.muted).child(a.recipe_summary)))
      .when(Boolean(openingInfo(a)), (el) => el.child(div().text_size(12).text_color(t.muted)
        .child(`How it opens: ${openingInfo(a).text}`)))
      .child(riskBox)
      .when(!blocked && caps.length > 0, (el) => el.child(this.explainBox(t, d)))
      .when((a.issues ?? []).length > 0, (el) => el.child(v_flex().gap(3)
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child("Validation"))
        .children(a.issues.map((i) =>
          div().text_size(12).text_color(i.severity === "error" ? t.blocked : t.muted).child(`${i.severity}: ${i.message}`)))))
      .when(groups.length > 0, (el) => el.child(v_flex().gap(10)
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child("Where it happens"))
        .children(groups.map(([cap, list]) => v_flex().gap(3)
          .child(div().text_size(12).text_color(this.capColor(t, cap)).child(`${cap} · ${list.length} ${list.length === 1 ? "place" : "places"}`))
          .children(list.slice(0, 3).map((f) =>
            v_flex().gap(1).pl(8)
              .child(div().text_size(12).text_color(t.muted).truncate().child(`${f.file}${f.line ? `:${f.line}` : ""}`))
              .child(div().text_size(12).text_color(t.muted).child(f.detail))))
          .when(list.length > 3, (el2) => el2.child(div().pl(8).text_size(12).text_color(t.muted).child(`…and ${list.length - 3} more`)))))
        .child(div().text_size(12).text_color(t.muted).child("Run `shepherd inspect` in a terminal for every location."))));

    const bar = v_flex().flex_none().px(12).py(10).gap(8).border_t(1).border_color(t.border)
      .when(blocked, (el) => el.child(div().text_size(12).text_color(t.blocked).child("This package has validation errors and cannot be installed.")))
      .when(!blocked, (el) => el.child(h_flex().gap(10).items_center()
        .child(this.button(t, "do-install", `Install ${a.name}`, (cx) => this.install(cx), { primary: true }))
        .child(div().text_size(12).text_color(t.muted).child(`Pinned to ${short(a.commit_sha)} · no keybindings`))));

    return { content, bar };
  }

  render(_cx) {
    const t = theme();
    const r = this.report;
    const inDetail = this.tab === "browse" && this.detail;

    let body;
    if (inDetail) body = this.detailBody(t);
    else if (this.tab === "browse") body = this.browseBody(t);
    else body = this.installedBody(t);

    const summary = r
      ? `${r.total_packages} installed · ${r.drifted_packages} edited · ${r.updates_available} updates`
      : "";

    const onInstalled = this.tab === "installed";
    return v_flex().size_full().bg(t.popover).text_size(13)
      .child(
        h_flex().flex_none().px(12).py(8).items_center().justify_between().border_b(1).border_color(t.border)
          .child(v_flex().gap(2)
            .child(div().font_semibold().text_color(t.foreground).child("Shepherd"))
            .child(div().text_size(12).text_color(t.muted).child(summary)))
          .child(h_flex().gap(4).items_center()
            .child(this.tabButton(t, "tab-installed", "Installed", onInstalled, (cx) => { this.tab = "installed"; cx.notify(); }))
            .child(this.tabButton(t, "tab-browse", "Browse", this.tab === "browse", (cx) => this.openBrowse(cx)))),
      )
      .child(body)
      .when(onInstalled, (el) => el.child(
        h_flex().flex_none().px(12).py(6).gap(8).items_center().justify_between().border_t(1).border_color(t.border)
          .child(div().text_size(12).text_color(t.muted).child("Update, or remove edited packages, in a terminal: shepherd update · remove --force"))
          .child(div().id("refresh").px(8).py(4).rounded(4).text_size(12).text_color(t.foreground).cursor_pointer()
            .hover((s) => s.bg(t.hover))
            .on_click((_e, cx) => this.refresh(cx))
            .child(this.loading ? "Refreshing…" : "Refresh")),
      ));
  }
}
