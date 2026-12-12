// Shepherd panel: see what `shepherd` manages, browse the herdr.dev gallery, and install with an
// audit first.
//
// Everything goes through the `shepherd` CLI (`status`, `browse`, `inspect`, `install`), so the
// same policy applies as in a terminal: your organization's allowlist, shipped-asset protection,
// checksums and the lockfile. The panel adds two safety rules of its own:
//   * the Install button only exists after the audit has loaded, and the install is pinned to the
//     exact commit that was audited (`--ref <sha>`);
//   * a package that uses any capability (exec, filesystem, ...) needs its name typed to confirm.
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

    this.detail = null; // { spec, title, stage, audit, error, result }
    this.search = null;
    this.confirm = null;

    if (checking()) {
      // `herdr-app check` renders with no host; keep the state objects out of it.
      return;
    }

    this.search = InputState.new({ placeholder: "Search the gallery, or paste herdr.dev/… or owner/repo" });
    this.confirm = InputState.new({ placeholder: "Type the package name to confirm" });
    this.search.on("change", (_e, cx) => this.scheduleSearch(cx));
    this.search.on("submit", (_e, cx) => this.runSearch(cx));
    this.confirm.on("change", (_e, cx) => cx.notify());

    const demo = props()?.demo;
    if (demo) {
      this.report = DEMO_STATUS;
      this.browse = DEMO_BROWSE;
      if (props()?.view === "browse") this.tab = "browse";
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
    this.detail = { spec, title, stage: "auditing", audit: null, error: null, result: null };
    this.confirm.set_value("");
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

  needsConfirm(audit) {
    return (audit.capabilities ?? []).length > 0;
  }

  confirmed(d) {
    return !this.needsConfirm(d.audit) || this.confirm.value().trim() === d.audit.name;
  }

  install(cx) {
    const d = this.detail;
    if (!d || d.stage !== "audit" || !d.audit || d.audit.error_count > 0) return;
    const sha = d.audit.commit_sha;
    if (!SHA_RE.test(sha) || !SPEC_RE.test(d.spec) || !this.confirmed(d)) return;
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

    return h_flex().id(`pkg-${p.installed_as}`).px(12).py(6).gap(8).items_center().justify_between()
      .hover((s) => s.bg(t.raised))
      .child(
        v_flex().gap(2).flex_1()
          .child(div().text_color(t.foreground).truncate().child(p.installed_as))
          .child(div().text_size(11).text_color(t.dim).child(`${p.kind} · ${short(p.commit_sha)}`)),
      )
      .child(h_flex().gap(4).children(badges));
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
            .child(div().text_size(11).text_color(t.dim).child(`★ ${fmtStars(c.stars)}`))),
      )
      .child(div().text_size(11).text_color(t.dim).child(`by ${c.owner}`))
      .when(Boolean(c.blurb), (el) => el.child(div().text_size(12).text_color(t.muted).truncate().child(c.blurb)));
  }

  // ---- screens -----------------------------------------------------------------------------

  installedBody(t) {
    const r = this.report;
    if (this.error) {
      return v_flex().p(12).gap(6)
        .child(div().text_color(t.blocked).child("Could not run shepherd"))
        .child(div().text_size(12).text_color(t.muted).child(this.error))
        .child(div().text_size(12).text_color(t.dim).child("Install it from github.com/mcilvena/shepherd and make sure it is on your PATH."));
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
      .child(Input.new(this.search).h(34))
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
        .children(notes.map((n) => div().px(12).py(4).text_size(11).text_color(t.dim).child(n)));
    }
    return v_flex().flex_1().child(controls).child(list);
  }

  detailBody(t) {
    const d = this.detail;
    const back = (cx) => { this.detail = null; cx.notify(); };
    const header = h_flex().px(12).py(8).gap(8).items_center().border_b(1).border_color(t.border)
      .child(this.button(t, "detail-back", "← Back", back))
      .child(div().text_color(t.foreground).truncate().flex_1().child(d.title));

    let body;
    if (d.stage === "auditing") {
      body = div().p(12).text_color(t.muted).child("Auditing… reading the package to see what it can do. Nothing is being installed.");
    } else if (d.stage === "error") {
      const auditFailed = d.failedStep !== "install";
      body = v_flex().p(12).gap(6)
        .child(div().text_color(t.blocked).child(auditFailed ? "Could not audit this package" : "Install failed"))
        .child(div().text_size(12).text_color(t.done).child(
          auditFailed ? "Nothing was installed. An audit only reads the package." : "The install did not complete."))
        .child(div().text_size(12).text_color(t.muted).child(d.error));
    } else if (d.stage === "installing") {
      body = div().p(12).text_color(t.muted).child("Installing…");
    } else if (d.stage === "done") {
      const note = d.result?.keys_skipped
        ? "This package ships keybindings. They were not merged; run `shepherd install` in a terminal to review them."
        : null;
      body = v_flex().p(12).gap(8)
        .child(div().text_color(t.done).child(`Installed ${d.audit.name}`))
        .child(div().text_size(12).text_color(t.muted).child(
          d.audit.kind === "layout"
            ? `Switch to it with: herdr-app do layout.switch --name ${d.audit.name}`
            : "Open it from the command palette, or restart Herdr if it does not appear."))
        .when(Boolean(note), (el) => el.child(div().text_size(12).text_color(t.accent).child(note)));
    } else {
      body = this.auditBody(t, d);
    }
    return v_flex().flex_1().child(header).child(body);
  }

  auditBody(t, d) {
    const a = d.audit;
    const caps = a.capabilities ?? [];
    const blocked = a.error_count > 0;
    const confirmed = this.confirmed(d);
    const findings = (a.findings ?? []).slice(0, 60);
    const risky = caps.some((c) => RISKY.has(c));

    const installBar = blocked
      ? div().text_size(12).text_color(t.blocked).child("This package has validation errors and cannot be installed.")
      : v_flex().gap(8)
        .when(caps.length > 0, (el) => el
          .child(div().text_size(12).text_color(risky ? t.blocked : t.accent)
            .child(risky
              ? "This package can run programs or change Herdr itself. Review the findings above, then type its name to confirm."
              : "This package reads or writes files. Review the findings above, then type its name to confirm."))
          .child(Input.new(this.confirm).h(32)))
        .child(h_flex().gap(8).items_center()
          .child(this.button(t, "do-install", `Install at ${short(a.commit_sha)}`, (cx) => this.install(cx), { primary: true, enabled: confirmed }))
          .child(div().text_size(11).text_color(t.dim).child("Pinned to the audited commit. Keybindings are skipped.")));

    return v_flex().id("audit").flex_1().overflow_y_scrollbar().p(12).gap(10)
      .child(v_flex().gap(2)
        .child(h_flex().gap(6).items_center()
          .child(div().font_semibold().text_color(t.foreground).child(a.name))
          .child(this.badge(t, a.kind, t.muted)))
        .child(div().text_size(11).text_color(t.dim).child(`${a.repo} @ ${short(a.commit_sha)}`)))
      .when(Boolean(a.recipe_summary), (el) => el.child(div().text_size(12).text_color(t.muted).child(a.recipe_summary)))
      .child(v_flex().gap(4)
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child("Capabilities"))
        .child(caps.length === 0
          ? div().text_size(12).text_color(t.done).child("None detected")
          : h_flex().gap(4).children(caps.map((c) => this.badge(t, c, this.capColor(t, c))))))
      .when((a.issues ?? []).length > 0, (el) => el.child(v_flex().gap(3)
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child("Validation"))
        .children(a.issues.map((i) =>
          div().text_size(11).text_color(i.severity === "error" ? t.blocked : t.muted).child(`${i.severity}: ${i.message}`)))))
      .when(findings.length > 0, (el) => el.child(v_flex().gap(3)
        .child(div().text_size(12).font_semibold().text_color(t.foreground).child("Where it happens"))
        .children(findings.map((f) =>
          v_flex().gap(1)
            .child(h_flex().gap(6).items_center()
              .child(div().text_size(11).text_color(this.capColor(t, f.kind)).child(f.kind))
              .child(div().text_size(11).text_color(t.dim).truncate().child(`${f.file}${f.line ? `:${f.line}` : ""}`)))
            .child(div().text_size(11).text_color(t.muted).child(f.detail))))
        .when((a.findings ?? []).length > findings.length, (el2) =>
          el2.child(div().text_size(11).text_color(t.dim).child(`…and ${a.findings.length - findings.length} more. Run \`shepherd inspect\` for the full list.`)))))
      .child(installBar);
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

    return v_flex().size_full().bg(t.popover).text_size(13)
      .child(
        h_flex().px(12).py(8).items_center().justify_between().border_b(1).border_color(t.border)
          .child(v_flex().gap(2)
            .child(div().font_semibold().text_color(t.foreground).child("Shepherd"))
            .child(div().text_size(11).text_color(t.dim).child(summary)))
          .child(h_flex().gap(4)
            .child(this.tabButton(t, "tab-installed", "Installed", this.tab === "installed", (cx) => { this.tab = "installed"; cx.notify(); }))
            .child(this.tabButton(t, "tab-browse", "Browse", this.tab === "browse", (cx) => this.openBrowse(cx)))
            .child(div().id("refresh").px(8).py(4).rounded(4).text_size(12).text_color(t.muted).cursor_pointer()
              .hover((s) => s.bg(t.hover))
              .on_click((_e, cx) => this.refresh(cx))
              .child(this.loading ? "…" : "↻"))),
      )
      .child(body)
      .child(
        div().px(12).py(6).border_t(1).border_color(t.border).text_size(11).text_color(t.dim)
          .child("Update, roll back and remove in a terminal: shepherd update --all · rollback · remove"),
      );
  }
}
