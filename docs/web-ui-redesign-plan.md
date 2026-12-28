# Mnemosyne v2 Web UI Redesign Plan (`mnemosyne-web`)

> **Goal:** Replace the cluttered 12-tab v1+v2 bolt-on UI (`app.js` + `v2.js` + `admin.js`) with a calm, dead-simple, v2-native **5-view Personal World Model UI** built with **zero-build static HTML/CSS/vanilla JS**, strict CSP, and zero `innerHTML`/`outerHTML` assignments.
>
> **Architecture Principle:** Zero business/routing logic in the browser. Every action calls the existing `mnemosyne-server` REST API through `/api/v1/*`.

---

## 0. Hard Security, Accessibility & Quality Invariants

1. **Strict CSP preserved** (`crates/mnemosyne-web/src/lib.rs`):
   `default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; form-action 'none'; frame-ancestors 'none'; base-uri 'none'`
   *(Note: adding `blob:` to `img-src` allows previewing uploaded receipt/attachment images fetched with bearer auth via `URL.createObjectURL` without weakening CSP.)*
2. **Zero `innerHTML` / `outerHTML` / `insertAdjacentHTML` / `document.write`** anywhere in any `.js` file. Every untrusted string (entry titles, Markdown bodies, LLM answers, table cells, file names) is rendered exclusively via `document.createTextNode` / `el(...)`.
3. **Zero external fonts/CDNs/build tools:** system font stack (`Inter, system-ui, -apple-system, ...` + `ui-monospace` for IDs/numbers/code), crisp inline SVG icons generated via `document.createElementNS("http://www.w3.org/2000/svg", ...)`.
4. **Make invalid states unrepresentable in the UI:** fixed dropdowns/pills instead of free text for known sets (`entry_types`, `tables`, `column types`, `providers`, `provider_models`, `8 routes`), hide irrelevant fields dynamically, disable refusable actions with a clear reason tooltip/hint.
5. **Simple UX first:** progressive disclosure everywhere — primary path is 1 click/type; advanced/destructive actions (raw query JSON, hard-forget, archive, raw config history) sit behind subtle toggles or secondary menus, never cluttering the main canvas.
6. **Responsive & light/dark native:** works cleanly on desktop (`≥1024px` left sidebar + centered reading width) and mobile (`<768px` compact bottom/top tab bar) in both light and dark mode (`prefers-color-scheme`, plus manual theme toggle in header/Settings).

---

## 1. File Structure (`crates/mnemosyne-web`)

Delete legacy `assets/app.js`, `assets/admin.js`, `assets/v2.js` and replace with modular, clean, focused scripts loaded via `<script defer>` (or native ES modules `<script type="module" src="/app.js">`):

```text
crates/mnemosyne-web/
├── src/lib.rs              # Embeds & serves static assets + /api/v1/* proxy
├── assets/
│   ├── index.html          # Minimal shell loading style.css + app.js (type="module")
│   ├── icon.svg            # App icon
│   ├── style.css           # Cohesive design system (light/dark tokens, layout, components)
│   ├── app.js              # Boot, auth gate, shell (5-item nav), hash router, global Cmd/Ctrl+K
│   ├── core.js             # API client, DOM helpers (el, svgIcon, toast, modal, confirm), safe Markdown + [[ent_...]] & [row:...]/[entry:...] citation renderer, date/money formatters
│   ├── views/
│   │   ├── today.js        # View 1: Quick Capture + ChangeSets (Clarify/Review/Undo) + Today/Week Briefing + Quick Trigger
│   │   ├── ask.js          # View 2: Unified Ask (Q&A) / Analyze (3 presets) / Chat (Assistant)
│   │   ├── knowledge.js    # View 3: Search + Type pills + List|Graph toggle + Entity Dossier / Note view + Create/Edit/Merge modals
│   │   ├── graph.js        # Interactive force/canvas graph (used in Knowledge -> Graph and Dossier local neighborhood)
│   │   ├── tables.js       # View 4: Table sidebar + clean spreadsheet grid + inline add/edit + sum footer + CSV + Visual Table Builder modal
│   │   └── settings.js     # View 5: Models & 8 Ordered Routes + Notifications + Entry Types + Export/Jobs + General & History
└── tests/web_and_proxy.rs  # Updated asset list, CSP, zero-innerHTML scan across ALL js files, proxy tests
```

*(Note: Using native ES modules `<script type="module" src="/app.js">` with static `import` paths like `./core.js`, `./views/today.js` keeps zero build step, gives clean module scoping without global namespace pollution, and works under `script-src 'self'`! Serve each route cleanly in `src/lib.rs`, e.g. `/app.js`, `/core.js`, `/views/today.js`, `/views/ask.js`, `/views/knowledge.js`, `/views/graph.js`, `/views/tables.js`, `/views/settings.js`, `/style.css`, `/icon.svg`.)*

---

## 2. Visual Design System (`assets/style.css`)

- **Aesthetic:** calm, warm-neutral editorial tool (inspired by Linear / Things / Obsidian minimal — **not** a cluttered admin dashboard).
- **Color tokens (`:root` + `@media (prefers-color-scheme: dark)` + `[data-theme="light"|"dark"]`):**
  - Surface ladder: `--bg`, `--surface`, `--surface-raised`, `--border`, `--border-subtle`.
  - Text ladder: `--text`, `--text-muted`, `--text-subtle`.
  - Semantic accents: `--accent` (calm indigo/slate-blue), `--ok` (sage green), `--warn` (amber), `--danger` (muted crimson), `--sensitive` (deep violet lock badge).
- **Layout Shell:**
  - Desktop: Slim left navigation rail (`220px` wide) with Mnemosyne wordmark, **5 primary links** with clean icons + live badge count on **Today** (pending ChangeSets + due triggers), subtle connection status + theme toggle + Sign Out at bottom.
  - Main content pane: clean max-width (`960px` for Today/Ask/Settings, full fluid width for Tables/Graph/Entity Dossier), generous padding (`24–32px`), sticky sub-header where helpful.
  - Mobile (`< 768px`): Left rail becomes a clean fixed bottom 5-icon tab bar; top header shows only active view title + primary action.
- **Sign-in Screen:** Minimal centered card with token input, "Keep me signed in on this device" checkbox, and a 1-line hint (`cat /var/lib/mnemosyne/admin.token`). Never leaks token in URLs or logs.

---

## 3. Exact Specification of the 5 Views

### View 1: **Today** (`#/today` — default landing page)
Designed for 5-second brain-offloading and zero-stress daily review.

1. **Quick Capture Hero Card (top of page):**
   - Single auto-growing textarea: *"Drop a thought, payment, decision, reminder, or drop a file/receipt..."*
   - Bottom toolbar inside the card:
     - **Attach file / receipt / audio** button (also drag-and-drop onto card):
       - Images/generic files -> `POST /v1/attachments` (`multipart/form-data`) -> shows chip (`receipt.jpg`, removable) and passes `attachment_ref` (or uploads via `POST /v1/capture/file` for PDF/DOCX/audio!).
       - Audio files -> optionally transcribes (`POST /v1/transcribe`) and routes text into `POST /v1/capture`!
     - **`Sensitive` toggle pill** (lock icon, off by default -> sets `sensitive: true` on `POST /v1/capture` / `POST /v1/transcribe`).
     - Primary button **`Capture`** (`Ctrl/Cmd + Enter` shortcut).
   - **Immediate inline result card** right below the capture box:
     - `applied` -> green summary card with affected operations + 1-click **`Undo`** button (`POST /v1/changesets/{id}/revert`).
     - `needs_clarification` -> amber card showing each `ClarificationQuestion` as clickable option buttons + free-text fallback if `MissingField` -> **`Submit Answer`** (`POST /v1/changesets/{id}/resolve`).
     - `pending_review` -> summary + clean list of proposed ops (`+ Row in salary-history`, `+ Note on Aram`, `+ Trigger`) + **`Confirm`** (`commit`) and **`Discard`** (`reject`) buttons.

2. **Needs Review — Open ChangeSets (shown automatically when count > 0, hidden/collapsed when empty!):**
   - Loads `GET /v1/changesets?status=needs_clarification` and `pending_review` (plus a subtle *"Recent applied (Undo)"* toggle).
   - Each `ChangeSet` is one compact card with human-readable operation badges, inline Clarification buttons, or `Confirm` / `Reject` buttons. Zero clutter when inbox is empty!

3. **Attention & Briefing (`GET /v1/briefing?scope=today|week|context`):**
   - Clean scope switch: **`Today`** | **`This Week`** | **`By Context`** + **`+ New Trigger`** button (opens a clean guided modal supporting `Once`, `Cron`, `Deadline`, `DataDateRelative`, `Drift`, `Context` — hiding irrelevant inputs based on chosen condition!).
   - Grouped sections (each omitted when empty, showing a calm *"All clear for today"* empty state if nothing is due):
     - **Due & Upcoming Triggers:** title, due time/condition badge, linked entity chip, 1-click **`Done`**, **`Snooze`** (1h / Tomorrow / Next week menu), **`Dismiss`**.
     - **Context Reminders** (when `By Context` is active or entity selected via entity picker).
     - **Drift & Stale Nudges:** entities needing check-in (`Drift`) and stale entries (`stale_after <= today`) with quick link to open the entry.

---

### View 2: **Ask** (`#/ask`)
One calm workspace with a 3-mode segmented control at the top: **`Ask`** | **`Analyze`** | **`Chat`**.

1. **Mode: `Ask` (`POST /v1/ask`):**
   - Large clean question input (*"How much did I spend on kitchen wiring?"*, *"Brief me on Aram before our 1:1"*) + `Sensitive` lock pill + `Allow raw data if no sensitive model` checkbox (tucked under a small options toggle).
   - Answer card:
     - Clean rendered Markdown answer with **clickable inline citations**: `[entry:ent_...]` opens `#/entry/<id>`; `[row:row_...]` opens `#/tables/<slug>?highlight=<row_id>`.
     - Subtle badge if `sensitive_data_touched` is true; clear notice if `synthesis_skipped_reason` (`403` / raw fallback).
     - Collapsible **"Sources & Data Used"** drawer showing exact SQL rows returned, dossiers read, and search hits so the owner can verify every number.

2. **Mode: `Analyze` (`POST /v1/analyze`):**
   - 3 clean visual preset cards (clicking one reveals only its specific fields):
     1. **Entity Brief (1:1 Prep):** Entity picker (`entity_id`) -> `preset: "entity_dossier_brief"`.
     2. **Budget vs Actual:** Table pickers for `payments_table` & `budget_table`, column pickers dynamically populated from the chosen tables' schemas (`group_by_column`, `amount_column`, `budget_column`), optional date range -> `preset: "budget_vs_actual"`.
     3. **Self-Patterns:** Date range (`from_date`, `to_date`) + multi-select checkboxes of log tables (`include_tables`) -> `preset: "self_patterns"`.
   - Renders the cited analysis + collapsible structured summary table (e.g. category variance table for `budget_vs_actual`).

3. **Mode: `Chat` (`POST /v1/converse`):**
   - Clean multi-turn message stream (session-local turns up to 60) with **`New Chat`** button, collapsible tool-call pills (showing which Mnemosyne tools the Assistant invoked), and `Enter` to send (`Shift+Enter` newline).

---

### View 3: **Knowledge** (`#/knowledge` & `#/entry/<id>`)
Unifies Search, Entities, Knowledge Notes, and the Knowledge Graph.

1. **Knowledge Browser (`#/knowledge`):**
   - Top bar: instant search input (`POST /v1/search`) + **`List | Graph`** segmented toggle + **`+ New`** button.
   - Filter bar: clickable type pills (`All`, `Entities Only`, plus each configured `entry_type` from `/v1/session`) + subtle `Show archived` checkbox.
   - **List mode:** clean cards showing title, type pill, lock icon if `sensitive`, aliases (if entity), snippet, and updated date. Clicking opens `#/entry/<id>`.
   - **Graph mode:** embeds the interactive canvas graph (`GET /v1/graph`) with type legend toggles, search highlight, drag/zoom, hover neighbors, and click-to-open `#/entry/<id>`.
   - **`+ New` modal:** pick `entry_type` (auto-shows `Aliases` and `Tracked fields` hints when `identifiable: true`), `title`, optional `slug`, `sensitive` checkbox, key-value custom `fields` editor, and Markdown `body` -> `POST /v1/entries`.

2. **Entity Dossier / Entry Detail (`#/entry/<id>`):**
   - Uses `GET /v1/entities/{id}/dossier` (for entities) or `GET /v1/entries/{id}` (for notes).
   - Clean header: Back link, Title, Type badge, Status badge, Sensitive lock badge, and clean action buttons: **`Edit`**, **`Merge…`** (for entities, opens entity search picker -> `POST /v1/entities/merge`), and **`⋯` overflow menu** (`Archive` / `Restore` / `Hard Forget` with confirmation).
   - Two-column desktop layout (stacked on mobile):
     - **Left (main):**
       - Rendered Markdown body (with clickable `[[ent_...]]` wikilinks).
       - **Related Tables** (for entities): one clean mini-table card per referencing table slice from `dossier.related_tables` (with direct link to full table and `+ Add Row` pre-filled with this entity's ID!).
       - **Context Triggers** for this entity (from `GET /v1/briefing?entity_id=<id>&scope=context`) + 1-click `+ Add Context Note/Trigger`.
     - **Right (sidebar):**
       - **Profile Fields** (`fields` key-value list) + **Aliases** chips.
       - **Field History Timeline** (`entity_field_history` grouped by field with `valid_from -> valid_to` dates, collapsible when long).
       - **Connections:** Outgoing links, Backlinks, and a **`Show Local Graph`** button.
       - **Provenance:** Attribution, Author, Sources, Stale-after date.

---

### View 4: **Tables** (`#/tables` & `#/tables/<slug>`)
Spreadsheet-simple structured data with zero raw JSON editing.

1. **Table Sidebar (left on desktop, dropdown selector on mobile):**
   - Lists active tables (`GET /v1/tables`) with title, row count badge, lock icon if `sensitive`, `auto` badge if `review_policy === "auto_apply"`, and **`+ New Table`** button.
2. **Table Workspace (right):**
   - Header: Table title, description, sensitivity & review-policy badges, **`+ Add Row`**, **`Export CSV`**, and **`Schema`** drawer/modal (inspect columns, add column, rename column, archive table via `PATCH/DELETE /v1/tables/{slug}`).
   - Quick filter bar: instant text filter across visible rows + `Show archived` toggle + column-header click to sort (`order_by` via `POST /v1/tables/query`).
   - **Data Grid:**
     - Clean, readable cells:
       - `entity_ref` / `multi_entity_ref` cells resolve `EntityId`s to **human-readable clickable Entity chips** (batch-resolved or cached from `/v1/search` / dossier titles — never raw ugly `ent_01J...` alone!).
       - `money` cells formatted cleanly (`1,200,000.00 AMD` right-aligned tabular numerals).
       - `attachment` cells show clickable preview/download link (`GET /v1/attachments/{sha256}`).
       - `bool` cells render crisp checkmarks; `enum` cells render tinted pills.
     - **Totals Footer:** automatically sums every `integer`, `decimal`, and `money` column across the current filtered rows (grouped by currency for `money` columns!).
     - Row click (or pencil icon) opens a clean slide-over / modal **Edit Row** form with type-appropriate inputs (date picker, enum select, checkbox, entity search picker for `entity_ref`, file upload for `attachment`) + `Save` / `Archive Row`.
3. **`+ New Table` Visual Column Builder Modal:**
   - Fields: Title (auto-generates valid `slug`), Description, `Sensitive` toggle, `Review Policy` (`pending_review` / `auto_apply`).
   - Interactive column list: `+ Add Column` with `name`, `type` dropdown (all 12 `ColumnType`s), dynamic type-specific sub-fields (e.g. `scale` for decimal, `default_currency` for money, comma-separated `values` for enum, `target_types` multi-select for `entity_ref`, `target_table` dropdown for `row_ref`), and `required` checkbox.

---

### View 5: **Settings** (`#/settings/<tab>`)
Merges old `Settings` and `Admin` into 5 clean sub-tabs:

1. **Models & Routes** *(default sub-tab)*:
   - **Providers section:** clean cards showing provider name, adapter (`openai-compatible` / `anthropic`), `base_url`, API key status, and prominent **`Allow sensitive data`** badge/toggle + `Edit` / `Delete` / `+ Add Provider`.
   - **Routes section (8 explicit routes, zero hidden fallbacks):**
     - One clean card per route (`capture`, `plan`, `ask`, `analyze`, `agent`, `vision`, `transcribe`, `embed`) with a 1-line plain-English description of what that route does.
     - Shows ordered numbered list (`1.`, `2.`, `3.`) of `{ provider, model, options }` with **`↑`**, **`↓`**, **`×`** controls and **`+ Add fallback model`** picker that dynamically fetches models via `GET /v1/admin/providers/{name}/models`!
     - Clear badge when a route is `(not configured)` — explaining it will error rather than fall back silently.
2. **Notifications:**
   - Owner notification preferences (`enabled`, `deliver_at`, `timezone`, `lead_days`, `channels` via `GET/PUT /v1/notifications/preferences`) + Delivery Channels list (`log`, `webhook`, `+ Add Channel`) + Scheduler tick settings.
3. **Entry Types:**
   - List of entry types showing `identifiable` & `extractable` badges and `tracked_fields` (`track_history`, `match_key`), with `+ Add / Edit / Remove` form.
4. **Export & Jobs:**
   - 1-click **`Download Obsidian Export (JSON bundle / individual files)`** (`POST /v1/export/obsidian`) and **`Download Full JSON Backup`** (`POST /v1/export/json`) as browser file downloads.
   - Background Capture Jobs status list (`GET /v1/capture/jobs`) with Cancel button for running jobs.
5. **General & History:**
   - Owner names, custom assistant/capture prompt instructions, and Configuration Revision History (`GET /v1/admin/history`).

---

## 4. Implementation & Verification Checklist

1. **Check exact server API contracts before writing each view** by reading `crates/mnemosyne-server/src/api_types.rs` and `crates/mnemosyne-server/src/rest.rs` — every request body must match `#[serde(deny_unknown_fields)]` exactly!
2. **Update `crates/mnemosyne-web/src/lib.rs`** to embed & serve the new asset tree (`index.html`, `icon.svg`, `style.css`, `app.js`, `core.js`, `views/{today,ask,knowledge,graph,tables,settings}.js`) and update CSP (`img-src 'self' blob:`).
3. **Delete obsolete assets** (`assets/admin.js`, `assets/v2.js`) so no dead JS remains.
4. **Update `crates/mnemosyne-web/tests/web_and_proxy.rs`** to:
   - Assert every new `.js`/`.css`/`.html`/`.svg` route returns `200 OK` with exact `Content-Type` and strict CSP headers.
   - Assert **zero** `.js` files contain `.innerHTML`, `outerHTML`, `insertAdjacentHTML`, or `document.write`.
   - Assert all `/api/v1/*` v2 endpoints pass through properly with bearer auth.
5. **Update `deploy/vm-test.nix`** (if it checks specific web asset URLs like `/v2.js` -> update to check `/app.js`, `/views/today.js`, `/views/tables.js`, etc.) and **`docs/user-guide.md`** §3 ("The web UI") to document the new 5-view UI.
6. **Validation gate:**
   ```bash
   cd /run/media/ssd2/self/projects/ephen/memory
   nix develop --command bash -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace'
   git diff --check
   nix flake check
   ```
