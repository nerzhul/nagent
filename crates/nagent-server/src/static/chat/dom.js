export const $ = (id) => document.getElementById(id);

export function lazyEl(id) {
  const iterator = function* () {};
  const makeStub = () => {
    const stub = function () {};
    return new Proxy(stub, {
      get(_t, prop) {
        if (prop === Symbol.iterator) return iterator;
        if (prop === "length") return 0;
        if (prop === "value"
            || prop === "innerHTML"
            || prop === "textContent"
            || prop === "outerHTML") return "";
        return makeStub();
      },
      has(_t, prop) {
        return prop === Symbol.iterator
          || prop === "length"
          || prop === "value"
          || prop === "innerHTML"
          || prop === "textContent";
      },
      set() { return true; },
      apply() { return makeStub(); },
      construct() { return makeStub(); },
    });
  };
  return new Proxy(
    { _id: id },
    {
      get(_t, prop) {
        if (prop === "_id") return id;
        const el = document.getElementById(id);
        if (el == null) return makeStub();
        const v = el[prop];
        return typeof v === "function" ? v.bind(el) : v;
      },
      set(_t, prop, value) {
        const el = document.getElementById(id);
        if (el == null) return true;
        el[prop] = value;
        return true;
      },
      has(_t, prop) {
        const el = document.getElementById(id);
        return el != null && prop in el;
      },
    },
  );
}
