import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const file = fileURLToPath(new URL("../dist/server/ssr.js", import.meta.url));
const code = readFileSync(file, "utf8");
const props = JSON.stringify({
  url: "/",
  serverTime: "Tue, 01 Dec 2026 10:00:00 GMT",
  rendering: "ssr",
  visits: 1,
  items: ["first", "second", "third"],
});

const ms = (t) => `${t.toFixed(3)} ms`;
const now = () => performance.now();

let t = now();
const context = vm.createContext({});
const tContext = now() - t;

t = now();
try {
  vm.runInContext(code, context, { filename: "ssr.js" });
} catch (e) {
  console.error(`error: bundle does not run in a bare JS engine: ${e.message}`);
  console.error("  add a polyfill to web/ssr.jsx or a function provided by the engine");
  process.exit(1);
}
const tLoad = now() - t;

t = now();
const html = context.SSR.render(props);
const tFirst = now() - t;

const N = 2000;
t = now();
for (let i = 0; i < N; i++) context.SSR.render(props);
const tWarm = (now() - t) / N;

const cold = tContext + tLoad + tFirst;
console.log(`bundle: ${(code.length / 1024).toFixed(0)} KB`);
console.log(`1. new context:             ${ms(tContext)}`);
console.log(`2. load + compile:          ${ms(tLoad)}`);
console.log(`3. first render (cold):     ${ms(tFirst)}`);
console.log(`4. warm render (x${N}):     ${ms(tWarm)}  ~ ${Math.round(1000 / tWarm)} renders/s per core`);
console.log(`\nfrom scratch on every request (1+2+3): ${ms(cold)} - ${Math.round(cold / tWarm)}x slower than warm`);
console.log(`\nHTML (${html.length} bytes):\n${html.slice(0, 200)}...`);
