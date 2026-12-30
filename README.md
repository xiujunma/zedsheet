<h1 align="center">Zedsheet</h1>

<p align="center">
  <b>A spreadsheet engine written in Rust, compiled to WebAssembly.</b><br>
  Canvas-rendered grid, a real formula engine, and Excel-grade features —<br>
  in a drop-in npm package with <b>zero JavaScript dependencies</b>.
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/zedsheet"><img alt="npm" src="https://img.shields.io/npm/v/zedsheet?color=cb3837&logo=npm"></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-000000?logo=rust&logoColor=white">
  <img alt="WebAssembly" src="https://img.shields.io/badge/WebAssembly-654FF0?logo=webassembly&logoColor=white">
  <img alt="tests" src="https://img.shields.io/badge/tests-659%20passing-brightgreen">
  <a href="https://github.com/xiujunma/zedsheet/blob/main/LICENSE"><img alt="MIT" src="https://img.shields.io/badge/license-MIT-blue"></a>
</p>

![Zedsheet — canvas grid, formula engine, currency formats, notes & links](./docs/screenshot.png)

---

- **A real formula engine** — 110+ functions, cross-sheet refs, dynamic arrays with spill, `LAMBDA`/`LET`, structured table refs, and a circular-reference guard.
- **One canvas, no framework** — the grid is drawn on a single `<canvas>`; the chrome is plain DOM. 45k lines of Rust, no React/Vue/jQuery anywhere.
- **Drops into any app** — `npm install zedsheet`. Self-contained ESM + `.wasm` + types + stylesheet with the icon sprite inlined. Nothing to copy.
- **Works on phones** — responsive breakpoints, touch selection with drag handles, pinch-zoom, long-press menus, and a view-only mount for casual look-up.

## Features

| Area | What you get |
|---|---|
| **Formulas** | 110+ functions (`SUM` `XLOOKUP` `SUMIFS` `TEXTJOIN` `IRR` `XNPV` `PMT` `STDEV.P` `OFFSET` `INDIRECT` …) · cross-sheet refs (`=Sheet2!A1`) · named ranges · array literals · `LET` / `LAMBDA` / `MAP` / `REDUCE` / `BYROW` / `MAKEARRAY` · circular-reference guard · dirty-flagged result cache, so an unrelated edit doesn't invalidate · refs auto-adjust on insert/delete |
| **Dynamic arrays** | `FILTER` `SORT` `SORTBY` `UNIQUE` `SEQUENCE` `RANDARRAY` · bare ranges (`=A1:B3`) · broadcast math (`=A1:A9*2`) · spill outlines, `#SPILL!` / `#CALC!` |
| **Formatting** | Number / currency / percent / custom format strings · date & time as serial numbers · fonts, colors, alignment, wrap · text rotation, shrink-to-fit, indent · borders incl. diagonal + double · conditional formatting with color scales, data bars & icon sets |
| **Analysis** | PivotTables (multi-value, date grouping, page filters, 5 aggregations) + slicers · tables with structured refs (`=SUM(Table1[Amount])`) · AutoFilter · 3-level sort · outline groups with `SUBTOTAL` · find & replace with regex |
| **Objects** | Charts — bar, line, pie, doughnut, area, scatter, bubble, radar, combo/secondary-axis, trendlines · sparklines · images · drawing shapes · notes & multi-author comment threads · hyperlinks |
| **Data integrity** | Data validation (list, number, text-length, email, phone) · sheet lock — an edit lock with an optional code, not encryption · per-sheet read-only · per-cell value **and** format locks |
| **Interop** | CSV / XLSX import + export (charts included on export) · ODS import · workbook JSON round-trip · opt-in localStorage + debounced IndexedDB autosave |
| **Interaction** | Fill handle with series detection & formula-ref shifting · multi-range Ctrl-click selection · merged cells · frozen panes · undo/redo · clipboard & keyboard shortcuts (incl. host-defined custom combos) · IME-safe editing · print with page breaks |

## Quick start

```sh
npm install zedsheet
```

```tsx
import "zedsheet/zedsheet.css";
import { useEffect } from "react";

export default function Sheet() {
  useEffect(() => {
    import("zedsheet").then(async (m) => {
      await m.default();                    // instantiate the .wasm once
      m.mount("#sheet");                    // or mount_with_options(...)
      m.on_change("#sheet", (json) => localStorage.setItem("wb", json));
    });
    return () => void import("zedsheet").then((m) => m.unmount("#sheet"));
  }, []);
  return <div id="sheet" style={{ width: "100%", height: "100%" }} />;
}
```

The container needs a size. **Next.js**: render client-side only —
`dynamic(() => import("./Sheet"), { ssr: false })`.

Full component: [`examples/react/ZedSheet.tsx`](./examples/react/ZedSheet.tsx) · bundler notes: [docs/REACT.md](./docs/REACT.md)

### JS API

Every call takes the container's CSS selector.

| | |
|---|---|
| `mount` / `mount_with_options` | Mount a workbook; options set `mode` (`"edit"`, `"view-only"`), `persist`, and chrome visibility |
| `get_data` / `load_data` | Snapshot / restore the whole workbook as JSON |
| `export_csv` / `import_csv` | Active sheet ⇄ CSV text |
| `export_xlsx` / `import_xlsx` / `import_ods` | Workbook ⇄ spreadsheet files |
| `on_change` | Fires with the serialized workbook after every edit |
| `setSheetReadOnly` / `isSheetReadOnly` | Lock or unlock a sheet, scoped to one mount |
| `unmount` | Tear down listeners and chrome — call it on SPA/React cleanup |
| `enable_idb_persist` | Debounced IndexedDB autosave, alongside localStorage |
| `set_custom_shortcut` | Bind a host callback to a key combo |
| `on_storage_error` | Report quota or write failures from the persistence layer |

## Run the demo

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk
trunk serve                 # live reload; mounts into #zedsheet in index.html
```

> Prefer `trunk build && cd dist && python3 -m http.server 8099` when verifying
> behavior — Trunk's auto-reload re-initializes the WASM module mid-session.

## Development

```sh
cargo build --target wasm32-unknown-unknown   # compile check (fast feedback)
cargo test                                    # 659 unit tests, native target
node scripts/build-npm.mjs                    # build the npm package into pkg/
```

Architecture notes live in [CLAUDE.md](./CLAUDE.md); the roadmap is in [BACKLOG.md](./BACKLOG.md).

## Scope

Zedsheet is a **single-user** spreadsheet. Multi-user live editing (CRDT/OT),
presence cursors, and share links are deliberately out of scope — they need a
backend. Undo history is per-session.

## Credits

Port of [x-spreadsheet](https://github.com/myliang/x-spreadsheet) by myliang (MIT).
Icon sprite assets originate from that project.
