// Run with `npm test` (`node --test`, which reads TypeScript as it is; no test framework).
// The modules under test import nothing at run time, which is what lets Node load them here.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { checkOptions, cliDefaultOf, sameValue } from "./cliCatalogue.ts";
import { DEFAULTS, FIXED_FLAGS, LEVELS, OPTIONS, isCliDefault, toArgs } from "./options.ts";
import { addCliStages, classify, genericStageLabel, stageIsRuntime, stageLabel } from "./stages.ts";

/** A catalogue that agrees with the UI's table: every flag with the kind and default the UI has. */
function agreeing() {
  const options = OPTIONS.map((o) => ({
    flag: o.flag,
    kind: o.kind === "bool" ? "flag" : o.kind === "choice" ? "enum" : o.kind === "number" ? "number" : "string",
    list: false,
    required: false,
    global: false,
    default: o.kind === "bool" || o.kind === "text" ? null : String(o.default),
    values: o.kind === "choice" ? o.choices.map((c) => c.value) : [],
    help: "",
  }));
  const fixed = FIXED_FLAGS.map((flag) => ({ flag, kind: "string", list: false, required: false, global: false, default: null, values: [], help: "" }));
  return { command: "build", version: "test", options: [...options, ...fixed], stages: ["texgen", "occlusion"] } as any;
}

/** The catalogue with one option changed. */
function withOption(flag: string, change: Record<string, unknown>) {
  const c = agreeing();
  c.options = c.options.map((o: any) => (o.flag === flag ? { ...o, ...change } : o));
  return c;
}

const flagValue = (args: string[], flag: string) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);

test("a catalogue that agrees with the table has no findings, and changes no command line", () => {
  const c = agreeing();
  assert.deepEqual(checkOptions(OPTIONS, FIXED_FLAGS, c), []);
  for (const values of [DEFAULTS, { ...DEFAULTS, ...LEVELS.quality.values }, { ...DEFAULTS, runtime: "lodforge", grass: "bto", billboardScale: 1.5 }]) {
    assert.deepEqual(toArgs(values, cliDefaultOf(c)), toArgs(values));
  }
});

test("a value that equals the CLI's default is left out; the UI's copy of the default does not decide", () => {
  // The table has --tree-models default off, --billboard-scale 1, --impostor-units-per-px 12.
  const ui = { ...DEFAULTS, treeLod: "ultra" };
  assert.equal(flagValue(toArgs(ui), "--tree-models"), undefined);
  assert.equal(flagValue(toArgs(ui), "--billboard-scale"), undefined);

  // The CLI's default moved to `generate`: the UI's `off` is no longer "nothing to send" ...
  const moved = cliDefaultOf(withOption("--tree-models", { default: "generate" }));
  assert.equal(flagValue(toArgs(ui, moved), "--tree-models"), "off");
  // ... and picking `generate` in the UI now is the default, so it is left out.
  assert.equal(flagValue(toArgs({ ...ui, treeModels: "generate" }, moved), "--tree-models"), undefined);
  assert.equal(flagValue(toArgs({ ...ui, treeModels: "generate" }), "--tree-models"), "generate");

  // The same for a number: the CLI now defaults to 1.5.
  const scaled = cliDefaultOf(withOption("--billboard-scale", { default: "1.5" }));
  assert.equal(flagValue(toArgs(ui, scaled), "--billboard-scale"), "1");
  assert.equal(flagValue(toArgs({ ...ui, billboardScale: 1.5 }, scaled), "--billboard-scale"), undefined);

  // A default the CLI prints differently is still the same value.
  const runtime = { ...DEFAULTS, runtime: "lodforge" };
  assert.equal(flagValue(toArgs(runtime, cliDefaultOf(withOption("--impostor-units-per-px", { default: "12.0" }))), "--impostor-units-per-px"), undefined);
  assert.equal(flagValue(toArgs(runtime, cliDefaultOf(withOption("--impostor-units-per-px", { default: "16" }))), "--impostor-units-per-px"), "12");
  assert.ok(sameValue(12, "12.0") && sameValue("off", "off") && !sameValue("off", "generate") && !sameValue("", "0"));
});

test("without a default from the CLI the UI's copy decides, as before", () => {
  const option = OPTIONS.find((o) => o.key === "grassDensity")!;
  // No catalogue; a catalogue without the flag; a catalogue that names no default.
  for (const cliDefault of [undefined, () => undefined, () => null]) {
    assert.ok(isCliDefault(option, 50, cliDefault));
    assert.ok(!isCliDefault(option, 55, cliDefault));
  }
  const bto = { ...DEFAULTS, grass: "bto" };
  assert.equal(flagValue(toArgs(bto, cliDefaultOf(withOption("--grass-density", { default: null }))), "--grass-density"), undefined);
  assert.equal(flagValue(toArgs({ ...bto, grassDensity: 70 }, cliDefaultOf(withOption("--grass-density", { default: null }))), "--grass-density"), "70");
});

test("options that are always sent stay so, and switches follow their flags", () => {
  const args = toArgs(DEFAULTS, cliDefaultOf(agreeing()));
  for (const flag of ["--preset", "--materials", "--bc7", "--tree-lod", "--atlas-max-tile", "--atlas-full-max-tile"]) assert.ok(args.includes(flag), flag);
  assert.ok(args.includes("--texgen") && args.includes("--lod-models") && !args.includes("--no-terrain"));
  assert.ok(toArgs({ ...DEFAULTS, terrain: false }, cliDefaultOf(agreeing())).includes("--no-terrain"));
});

test("an option the CLI lacks or takes differently is an error; a differing default is a warning", () => {
  const messages = (c: any, level: string) => checkOptions(OPTIONS, FIXED_FLAGS, c).filter((f) => f.level === level).map((f) => f.message);
  const missing = agreeing();
  missing.options = missing.options.filter((o: any) => o.flag !== "--windows" && o.flag !== "--mo2-mod");
  assert.equal(messages(missing, "error").length, 2);
  assert.ok(messages(missing, "error").some((m) => m.startsWith("--windows ")) && messages(missing, "error").some((m) => m.startsWith("--mo2-mod:")));
  // A switch for an option that takes a value, a value for a flag, a number for a string.
  assert.equal(messages(withOption("--windows", { kind: "string" }), "error").length, 1);
  assert.equal(messages(withOption("--preset", { kind: "flag" }), "error").length, 1);
  assert.equal(messages(withOption("--billboard-scale", { kind: "string" }), "error").length, 1);
  assert.equal(messages(withOption("--exclude-mod", { kind: "flag" }), "error").length, 1);
  // A choice the CLI's enum does not have; numeric choices fit an integer or number option.
  assert.match(messages(withOption("--grass", { values: ["off", "bto"] }), "error")[0], /does not take go/);
  assert.deepEqual(messages(withOption("--impostor-max-frame", { kind: "integer", values: [] }), "error"), []);
  assert.equal(messages(withOption("--bc7", { kind: "integer", values: [] }), "error").length, 1);
  // A free string where the UI offers choices is fine (`--preset`).
  assert.deepEqual(messages(withOption("--preset", { kind: "string", values: [] }), "error"), []);
  // Defaults: a different one warns, a missing one is a note, the same one printed otherwise is neither.
  assert.match(messages(withOption("--tree-models", { default: "generate" }), "warning")[0], /--tree-models .* off differs from the CLI's generate/);
  assert.equal(messages(withOption("--atlas-max-tile", { default: null }), "note").length, 1);
  assert.deepEqual(checkOptions(OPTIONS, FIXED_FLAGS, withOption("--far-lod-match", { default: "0.50" })), []);
});

test("stage ids the CLI reports without a label of the UI's get a generic one", () => {
  assert.equal(genericStageLabel("runtime-heightfield"), "Runtime heightfield");
  // Before the CLI is asked: an unknown id is shown as it is and is no stage for the log.
  assert.equal(stageLabel("brand-new-stage"), "brand-new-stage");
  assert.equal(classify("brand-new-stage: disk full", true).failed, undefined);
  const { unlabelled, unknownToCli } = addCliStages(["texgen", "occlusion", "brand-new-stage", "runtime-trees"]);
  assert.deepEqual(unlabelled, ["brand-new-stage"]);
  assert.ok(unknownToCli.includes("terrain-meshes") && !unknownToCli.includes("texgen"));
  assert.equal(stageLabel("brand-new-stage"), "Brand new stage");
  assert.deepEqual(classify("Tamriel brand-new-stage: disk full", true).failed, { world: "Tamriel", stage: "brand-new-stage" });
  // The UI's own labels and runtime marks are untouched.
  assert.equal(stageLabel("texgen"), "Billboards (TexGen)");
  assert.ok(stageIsRuntime("runtime-trees") && !stageIsRuntime("brand-new-stage") && !stageIsRuntime("texgen"));
});

test("the UI's table fits the CLI built in this workspace", (t) => {
  const exe = fileURLToPath(new URL("../../../../target/debug/lodforge.exe", import.meta.url));
  if (!existsSync(exe)) return t.skip("no target/debug/lodforge.exe");
  let text: string;
  try {
    text = execFileSync(exe, ["build", "--describe"], { encoding: "utf8" });
  } catch {
    return t.skip("this lodforge.exe has no build --describe");
  }
  const catalogue = JSON.parse(text.split(/\r?\n/).reverse().find((l) => l.trim().startsWith("{"))!);
  const findings = checkOptions(OPTIONS, FIXED_FLAGS, catalogue);
  assert.deepEqual(findings.filter((f) => f.level !== "note"), []);
  // Same version, same command lines: the CLI's defaults are the UI's.
  for (const values of [DEFAULTS, { ...DEFAULTS, ...LEVELS.performance.values }, { ...DEFAULTS, ...LEVELS.quality.values, runtime: "lodforge" }]) {
    assert.deepEqual(toArgs(values, cliDefaultOf(catalogue)), toArgs(values));
  }
  assert.ok(catalogue.stages.length >= 20);
});
