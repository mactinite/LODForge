// What the CLI says a build takes (`lodforge build --describe`, handed on by the backend's
// `build_catalogue` command), and the check of the UI's own option table against it. The UI's
// table (options.ts) stays the source of labels, grouping and layout; the catalogue is the
// source of what exists, of what kind it is and of the CLI's defaults.
//
// Nothing here touches the window or the backend, so it runs under `node --test` as it is
// (catalogue.test.ts).

import type { Option } from "./options";

/** One option of `lodforge build`, as the CLI describes it. */
export interface CatalogueOption {
  /** The long flag, with its dashes (`--preset`). */
  flag: string;
  /** `flag` takes no value; `enum` takes one of `values`. */
  kind: "flag" | "enum" | "path" | "integer" | "number" | "string";
  /** Takes several values (comma separated, or given more than once). */
  list: boolean;
  required: boolean;
  /** A `lodforge` option every command takes. */
  global: boolean;
  /** The default as it would be typed; `null` without one. */
  default: string | null;
  values: string[];
  help: string;
}

export interface Catalogue {
  command: string;
  version: string;
  options: CatalogueOption[];
  /** Every stage id a `--json` event can name. */
  stages: string[];
}

/**
 * The CLI's default of a flag as it would be typed: `null` when the CLI has none, `undefined`
 * when it is not known (no catalogue, or the flag is not in it).
 */
export type CliDefault = (flag: string) => string | null | undefined;

export function cliDefaultOf(catalogue: Catalogue): CliDefault {
  const byFlag = new Map(catalogue.options.map((o) => [o.flag, o.default]));
  return (flag) => byFlag.get(flag);
}

/** What the check found: `error` the build would be refused or misread, `warning` the two tables disagree, `note` could not be compared. */
export interface Finding {
  level: "error" | "warning" | "note";
  message: string;
}

const isNumber = (s: string) => s.trim() !== "" && Number.isFinite(Number(s));

/** Whether a value the UI holds and a default the CLI prints are the same value (`12` and `12.0` are). */
export function sameValue(ui: string | number | boolean, cli: string): boolean {
  const u = String(ui);
  return u === cli || (isNumber(u) && isNumber(cli) && Number(u) === Number(cli));
}

/**
 * Checks the UI's options against the catalogue: every flag the UI can send (`fixedFlags`: the
 * ones outside the option table) must exist, with a kind the UI's control fits; defaults that
 * differ are reported.
 */
export function checkOptions(options: Option[], fixedFlags: string[], catalogue: Catalogue): Finding[] {
  const byFlag = new Map(catalogue.options.map((o) => [o.flag, o]));
  const out: Finding[] = [];
  for (const flag of fixedFlags) {
    if (!byFlag.has(flag)) out.push({ level: "error", message: `${flag}: the UI sends it, but lodforge ${catalogue.version} has no such build option` });
  }
  for (const o of options) {
    const c = byFlag.get(o.flag);
    if (!c) {
      out.push({ level: "error", message: `${o.flag} (${o.label}): lodforge ${catalogue.version} has no such build option` });
      continue;
    }
    const mismatch = (why: string) => out.push({ level: "error", message: `${o.flag} (${o.label}): ${why}` });
    switch (o.kind) {
      case "bool":
        if (c.kind !== "flag") mismatch(`the UI has a switch, the CLI takes a ${c.kind} value`);
        continue; // A flag has no default to compare: it is on or absent.
      case "choice": {
        if (c.kind === "flag") mismatch("the UI sends a value, the CLI takes none");
        const values = o.choices.map((x) => x.value);
        const unknown = c.kind === "enum" ? values.filter((v) => !c.values.includes(v)) : c.kind === "integer" || c.kind === "number" ? values.filter((v) => !isNumber(v)) : [];
        if (unknown.length) mismatch(`the CLI does not take ${unknown.join(", ")}${c.kind === "enum" ? ` (it takes ${c.values.join(", ")})` : ` (it takes a ${c.kind})`}`);
        break;
      }
      case "number":
        if (c.kind !== "integer" && c.kind !== "number") mismatch(`the UI sends a number, the CLI takes ${c.kind === "flag" ? "no value" : `a ${c.kind}`}`);
        break;
      case "text":
        if (c.kind === "flag") mismatch("the UI sends a value, the CLI takes none");
        continue; // Text is sent when it is not empty; there is no default to compare.
    }
    if (c.kind === "flag") continue;
    if (c.default === null) out.push({ level: "note", message: `${o.flag} (${o.label}): the CLI names no default; the UI's (${o.default}) decides what is left out` });
    else if (!sameValue(o.default, c.default)) out.push({ level: "warning", message: `${o.flag} (${o.label}): the UI's default ${o.default} differs from the CLI's ${c.default}; the CLI's decides what is left out` });
  }
  return out;
}
