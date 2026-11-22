// The build's option list and stage ids as the UI knows them, in one place: every screen takes
// them from here, so where they come from can change without touching the screens.
//
// The tables are hand-kept: options.ts (the options with their labels, grouping and layout, the
// quality levels and the command line they make) and stages.ts (the stage ids with their labels,
// and how build output is graded by them). At start-up they are checked against what the CLI
// itself says a build takes (`lodforge build --describe`, cliCatalogue.ts): an option the CLI
// lacks or takes differently is reported, the CLI's defaults decide which options are left out
// of the command line, and stage ids the tables lack get a generic label.

import { COMMANDS, invoke } from "./backend";
import { Catalogue, Finding, checkOptions, cliDefaultOf } from "./cliCatalogue";
import { FIXED_FLAGS, OPTIONS, Values, toArgs as optionArgs } from "./options";
import { addCliStages } from "./stages";

export type { Choice, Group, Option, OptionValue, Values } from "./options";
export { ATLAS_TILES, DEFAULTS, GROUPS, LEVELS, OPTIONS, expectedStages, isRuntime, levelOf, optionByKey } from "./options";
export type { LogLevel, LogLine } from "./stages";
export { classify, stageIsRuntime, stageLabel } from "./stages";
export type { Catalogue, Finding } from "./cliCatalogue";

/** What the CLI describes of itself; `null` until it was asked, and with a CLI that cannot. */
let cli: Catalogue | null = null;

/** The CLI arguments for the options; what equals the CLI's default is left out. */
export function toArgs(v: Values): string[] {
  return optionArgs(v, cli ? cliDefaultOf(cli) : undefined);
}

/**
 * Asks the backend for the CLI's catalogue and checks the tables against it. The findings go to
 * the console; the errors (options this lodforge.exe would refuse or misread) are returned for
 * the window to show. Without a catalogue (an older lodforge.exe) nothing is checked and the
 * UI's own defaults decide, as before.
 */
export async function loadCatalogue(): Promise<{ catalogue: Catalogue | null; errors: Finding[] }> {
  let found: Catalogue | null = null;
  try {
    found = await invoke<Catalogue | null>(COMMANDS.buildCatalogue);
  } catch (e) {
    console.warn(`lodforge build --describe: ${String(e)}`);
  }
  cli = found;
  if (!found) {
    console.info("No build catalogue from the CLI: the option table is not checked, and the UI's defaults decide what is left out.");
    return { catalogue: null, errors: [] };
  }
  const findings = checkOptions(OPTIONS, FIXED_FLAGS, found);
  for (const f of findings) (f.level === "note" ? console.info : console.warn)(`build options: ${f.message}`);
  const stages = addCliStages(found.stages);
  if (stages.unlabelled.length) console.info(`build stages without a label of their own: ${stages.unlabelled.join(", ")}`);
  if (stages.unknownToCli.length) console.warn(`build stages the CLI does not name: ${stages.unknownToCli.join(", ")}`);
  return { catalogue: found, errors: findings.filter((f) => f.level === "error") };
}
