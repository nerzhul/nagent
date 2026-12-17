const state = new Map();
const queues = new Map();

function injectCss(href) {
  return new Promise((resolve, reject) => {
    const link = document.createElement("link");
    link.rel = "stylesheet";
    link.href = href;
    link.onload = () => resolve();
    link.onerror = () => reject(new Error("vendor-lazy: failed to load " + href));
    document.head.appendChild(link);
  });
}

function injectScript(src) {
  return new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = src;
    script.onload = () => resolve();
    script.onerror = () => reject(new Error("vendor-lazy: failed to load " + src));
    document.head.appendChild(script);
  });
}

function ensure(key, assets, onLoad) {
  const current = state.get(key);
  if (current === "ready") {
    onLoad();
    return;
  }
  if (current === "loading") {
    queues.get(key).push(onLoad);
    return;
  }
  if (current === "failed") {
    return;
  }
  state.set(key, "loading");
  const queue = [onLoad];
  queues.set(key, queue);
  (async () => {
    for (const asset of assets) {
      if (asset.endsWith(".css")) {
        await injectCss(asset);
      } else {
        await injectScript(asset);
      }
    }
  })()
    .then(() => {
      state.set(key, "ready");
      for (const cb of queue) cb();
    })
    .catch((e) => {
      state.set(key, "failed");
      console.warn("vendor-lazy: asset load failed", e);
    });
}

export function ensureHighlight(onLoad) {
  ensure(
    "highlight",
    [
      "/static/vendor/highlight/github-dark.min.css",
      "/static/vendor/highlight/highlight.min.js",
    ],
    onLoad
  );
}

export function ensureKatex(onLoad) {
  ensure(
    "katex",
    [
      "/static/vendor/katex/katex.min.css",
      "/static/vendor/katex/katex.min.js",
      "/static/vendor/katex/contrib/auto-render.min.js",
    ],
    onLoad
  );
}