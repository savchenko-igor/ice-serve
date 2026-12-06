const g = globalThis;

const later = (fn) => Promise.resolve().then(fn);

if (typeof g.queueMicrotask !== "function") {
  g.queueMicrotask = later;
}

if (typeof g.setTimeout !== "function") {
  g.setTimeout = (fn, _ms, ...args) => (later(() => fn(...args)), 0);
  g.clearTimeout = () => {};
}

if (typeof g.MessageChannel !== "function") {
  g.MessageChannel = class MessageChannel {
    constructor() {
      this.port1 = { onmessage: null, postMessage: (data) => later(() => this.port2.onmessage?.({ data })) };
      this.port2 = { onmessage: null, postMessage: (data) => later(() => this.port1.onmessage?.({ data })) };
    }
  };
}

if (typeof g.TextEncoder !== "function") {
  g.TextEncoder = class TextEncoder {
    get encoding() {
      return "utf-8";
    }
    encode(input = "") {
      const bytes = [];
      for (const ch of String(input)) {
        const c = ch.codePointAt(0);
        if (c < 0x80) bytes.push(c);
        else if (c < 0x800) bytes.push(0xc0 | (c >> 6), 0x80 | (c & 63));
        else if (c < 0x10000) bytes.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
        else bytes.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
      }
      return new Uint8Array(bytes);
    }
  };
}

if (typeof g.console !== "object") {
  const noop = () => {};
  g.console = { log: noop, info: noop, warn: noop, error: noop, debug: noop };
}
