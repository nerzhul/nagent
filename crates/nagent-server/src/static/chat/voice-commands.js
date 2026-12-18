const VOICE_COMMANDS = [
  { id: "stop", pattern: /\b(stop|arr[eê]te|arr[eê]ter)\b/i },
  { id: "new-chat", pattern: /\b(nouvelle conversation|new chat)\b/i },
  { id: "clear", pattern: /\b(efface|clear|delete)\b/i },
  { id: "send", pattern: /\b(envoie|send)\b/i },
];

export function classifyVoiceCommand(transcript) {
  const text = String(transcript || "");
  for (const cmd of VOICE_COMMANDS) {
    if (cmd.pattern.test(text)) return cmd.id;
  }
  return null;
}

export function createVoiceCommandGate(actions) {
  let fired = false;
  let suppressed = false;
  return {
    reset() {
      fired = false;
      suppressed = false;
    },
    onPartial(transcript) {
      if (fired) return false;
      const id = classifyVoiceCommand(transcript);
      if (!id) return false;
      const action = actions && actions[id];
      if (typeof action !== "function") return false;
      fired = true;
      suppressed = true;
      action();
      return true;
    },
    shouldSuppressFinal() {
      return suppressed;
    },
  };
}