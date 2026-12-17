export const ALL_REASONING_LEVELS = Object.freeze(["off", "auto", "low", "medium", "high"]);

const EFFORT_LEVELS = Object.freeze(["low", "medium", "high"]);

export function resolveReasoningOptions(knownLevels, currentLevel) {
  if (!Array.isArray(knownLevels)) {
    return { options: [...ALL_REASONING_LEVELS], dropped: false };
  }
  const options = ["off", "auto"];
  for (const level of EFFORT_LEVELS) {
    if (knownLevels.includes(level)) options.push(level);
  }
  const dropped = EFFORT_LEVELS.includes(currentLevel)
    && !knownLevels.includes(currentLevel);
  if (dropped) {
    options.push(currentLevel);
  }
  return { options, dropped };
}
