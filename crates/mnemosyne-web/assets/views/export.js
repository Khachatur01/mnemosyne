// View 6: Export — On-demand Obsidian Markdown + CSV and canonical JSON backups.

import {
  api,
  buildTarArchive,
  busy,
  checkbox,
  downloadBlob,
  el,
  localToday,
  svgIcon,
  toast,
  viewHeader,
} from "../core.js";

export async function exportView() {
  const includeArchived = checkbox("Include archived entries & tables", false);
  const expMsg = el("div");
  const obsidianTarBtn = el(
    "button",
    { type: "button", class: "primary small" },
    svgIcon("download", 13),
    "Download Obsidian Archive (.tar)",
  );
  const obsidianJsonBtn = el(
    "button",
    { type: "button", class: "small" },
    svgIcon("download", 13),
    "Download Obsidian Bundle (.json)",
  );
  const jsonBtn = el(
    "button",
    { type: "button", class: "small" },
    svgIcon("download", 13),
    "Download Full JSON Backup",
  );

  obsidianTarBtn.addEventListener("click", () =>
    busy(obsidianTarBtn, expMsg, async () => {
      const bundle = await api("POST", "/v1/export/obsidian", { include_archived: includeArchived.input.checked });
      const tar = buildTarArchive(bundle.files || []);
      downloadBlob(`mnemosyne-obsidian-${localToday()}.tar`, tar, "application/x-tar");
      toast("success", `Exported ${bundle.entry_count} entries and ${bundle.table_count} tables.`);
    }),
  );

  obsidianJsonBtn.addEventListener("click", () =>
    busy(obsidianJsonBtn, expMsg, async () => {
      const bundle = await api("POST", "/v1/export/obsidian", { include_archived: includeArchived.input.checked });
      downloadBlob(`mnemosyne-obsidian-${localToday()}.json`, JSON.stringify(bundle, null, 2), "application/json");
      toast("success", `Downloaded Obsidian bundle (${bundle.files.length} files).`);
    }),
  );

  jsonBtn.addEventListener("click", () =>
    busy(jsonBtn, expMsg, async () => {
      const snap = await api("POST", "/v1/export/json", { include_archived: includeArchived.input.checked });
      downloadBlob(`mnemosyne-backup-${localToday()}.json`, JSON.stringify(snap, null, 2), "application/json");
      toast("success", `Exported JSON snapshot v${snap.version}.`);
    }),
  );

  const exportCard = el(
    "section",
    { class: "card stack" },
    el("h3", null, "Portable Exports"),
    el("p", { class: "hint m-0" }, "Export your entire world model on demand as Obsidian Markdown + CSV tables or a canonical JSON backup."),
    includeArchived.label,
    el("div", { class: "actions" }, obsidianTarBtn, obsidianJsonBtn, jsonBtn),
    expMsg,
  );

  return el(
    "div",
    { class: "stack" },
    viewHeader("Export", "Download your world model as Obsidian Markdown + CSV tables or a canonical JSON backup."),
    exportCard,
  );
}
