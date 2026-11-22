// The build's option list and stage ids as the UI knows them, in one place: every screen takes
// them from here, so where they come from can change without touching the screens. Today that
// is the hand-kept tables of options.ts (the options, their defaults, the quality levels and the
// command line they make) and stages.ts (the stage ids with their labels, and how build output
// is graded by them).

export type { Choice, Group, Option, OptionValue, Values } from "./options";
export { ATLAS_TILES, DEFAULTS, GROUPS, LEVELS, OPTIONS, expectedStages, isRuntime, levelOf, optionByKey, toArgs } from "./options";
export type { LogLevel, LogLine } from "./stages";
export { classify, stageIsRuntime, stageLabel } from "./stages";
