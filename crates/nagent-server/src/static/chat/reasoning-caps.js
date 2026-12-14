export const ALL_REASONING_LEVELS = Object.freeze(["off", "auto", "low", "medium", "high"]);

const EFFORT_LEVELS = Object.freeze(["low", "medium", "high"]);

const capsByModel = new Map();

export function buildCapabilityMap(groups) {
  const map = new Map();
  for (const g of Array.isArray(groups) ? groups : []) {
    for (const m of Array.isArray(g.models) ? g.models : []) {
      const fullId = m.full_id || m.id || "";
      if (!fullId) continue;
      const levels = m.reasoning && Array.isArray(m.reasoning.levels)
        ? m.reasoning.levels.filter((l) => EFFORT_LEVELS.includes(l))
        : undefined;
      map.set(fullId, levels);
    }
  }
  return map;
}

export function registerReasoningCaps(groups) {
  capsByModel.clear();
  for (const [k, v] of buildCapabilityMap(groups)) capsByModel.set(k, v);
}

export function reasoningCapsFor(fullId) {
  if (!fullId) return undefined;
  return capsByModel.get(fullId);
}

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