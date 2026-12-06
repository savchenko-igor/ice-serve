import * as esbuild from "esbuild";
import { copyFile, mkdir, rm } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const dev = process.argv.includes("--dev");
const watch = process.argv.includes("--watch");
const root = fileURLToPath(new URL("..", import.meta.url));
const dist = join(root, "dist");

const common = {
  absWorkingDir: root,
  bundle: true,
  jsx: "automatic",
  target: "es2020",
  minify: !dev,
  logLevel: "info",
  define: { "process.env.NODE_ENV": JSON.stringify(dev ? "development" : "production") },
};

const client = {
  ...common,
  entryPoints: ["web/client.jsx"],
  outfile: "dist/client/assets/client.js",
  platform: "browser",
  format: "iife",
  sourcemap: true,
};

const server = {
  ...common,
  entryPoints: ["web/ssr.jsx"],
  outfile: "dist/server/ssr.js",
  platform: "browser",
  format: "iife",
  globalName: "SSR",
};

await rm(dist, { recursive: true, force: true });
await mkdir(join(dist, "client"), { recursive: true });
for (const file of ["index.html", "style.css"]) {
  await copyFile(join(root, "web", file), join(dist, "client", file));
}

if (watch) {
  const contexts = await Promise.all([esbuild.context(client), esbuild.context(server)]);
  await Promise.all(contexts.map((ctx) => ctx.watch()));
  console.log("Watching web/ ... (index.html and style.css are copied only at startup)");
} else {
  await Promise.all([esbuild.build(client), esbuild.build(server)]);
}
