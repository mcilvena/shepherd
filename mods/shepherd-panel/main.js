// Shepherd panel: read-only view of what `shepherd` manages in this Herdr home.
// Runs `shepherd status --json`; to change anything, use the CLI (it audits and asks first).

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { exec, theme, checking, props } from "herdr";

const REFRESH_MS = 60_000;

const DEMO = {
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

export default class ShepherdPanel extends View {
  init(_props, cx) {
    this.report = null;
    this.error = null;
    this.loading = false;
    if (checking()) return;
    if (props()?.demo) {
      this.report = DEMO;
      return;
    }
    cx.timer.every(REFRESH_MS, (cx) => this.refresh(cx));
    this.refresh(cx);
  }

  refresh(cx) {
    if (this.loading) return;
    this.loading = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await exec("shepherd", ["status", "--json"], { timeout: 20_000 });
        if (r.code !== 0 && !r.stdout.trim()) {
          this.error = r.stderr.trim() || `shepherd exited with ${r.code}`;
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

  badge(t, text, color) {
    return div().px(6).rounded(4).text_size(11).text_color(color).border(1).border_color(color).child(text);
  }

  row(t, p) {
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
          .child(div().text_size(11).text_color(t.dim).child(`${p.kind} · ${p.commit_sha}`)),
      )
      .child(h_flex().gap(4).children(badges));
  }

  render(_cx) {
    const t = theme();
    const r = this.report;

    let body;
    if (this.error) {
      body = v_flex().p(12).gap(6)
        .child(div().text_color(t.blocked).child("Could not run shepherd"))
        .child(div().text_size(12).text_color(t.muted).child(this.error))
        .child(div().text_size(12).text_color(t.dim).child("Install it from github.com/mcilvena/shepherd and make sure it is on your PATH."));
    } else if (!r) {
      body = div().p(12).text_color(t.muted).child("Loading…");
    } else if (r.packages.length === 0) {
      body = v_flex().p(12).gap(6)
        .child(div().text_color(t.foreground).child("Nothing installed with Shepherd yet"))
        .child(div().text_size(12).text_color(t.muted).child("Try: shepherd install herdr.dev/layouts/herdrdev/pasture"));
    } else {
      body = v_flex().id("pkg-list").flex_1().overflow_y_scrollbar().py(4)
        .children(r.packages.map((p) => this.row(t, p)));
    }

    const summary = r
      ? `${r.total_packages} installed · ${r.drifted_packages} edited · ${r.updates_available} updates`
      : "";

    return v_flex().size_full().bg(t.popover).text_size(13)
      .child(
        h_flex().px(12).py(8).items_center().justify_between().border_b(1).border_color(t.border)
          .child(v_flex().gap(2)
            .child(div().font_semibold().text_color(t.foreground).child("Shepherd"))
            .child(div().text_size(11).text_color(t.dim).child(summary)))
          .child(
            div().id("refresh").px(8).py(4).rounded(4).text_size(12).text_color(t.foreground)
              .hover((s) => s.bg(t.hover))
              .on_click((_e, cx) => this.refresh(cx))
              .child(this.loading ? "Refreshing…" : "Refresh"),
          ),
      )
      .child(body)
      .child(
        div().px(12).py(6).border_t(1).border_color(t.border).text_size(11).text_color(t.dim)
          .child("Change things in a terminal: shepherd update --all · rollback · remove"),
      );
  }
}
