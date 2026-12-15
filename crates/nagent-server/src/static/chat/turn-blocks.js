export function ensureTurnBlocks(bubbleEl) {
  if (!bubbleEl) return null;
  let host = bubbleEl._turnBlocksEl;
  if (host && host.isConnected) return host;
  host = document.createElement("div");
  host.className = "turn-blocks";
  bubbleEl.appendChild(host);
  bubbleEl._turnBlocksEl = host;
  return host;
}

export function appendTurnChild(bubbleEl, node) {
  const host = ensureTurnBlocks(bubbleEl);
  if (!host || !node) return null;
  host.appendChild(node);
  return node;
}

export function currentTextBlock(bubbleEl) {
  const host = ensureTurnBlocks(bubbleEl);
  if (!host) return null;
  let block = bubbleEl._textBlockEl;
  if (block && block.isConnected) return block;
  block = document.createElement("div");
  block.className = "turn-block turn-block--text";
  host.appendChild(block);
  bubbleEl._textBlockEl = block;
  return block;
}

export function closeTextBlock(bubbleEl) {
  if (!bubbleEl) return;
  bubbleEl._textBlockEl = null;
}