import "./ssr-polyfills.js";
import { renderToString } from "react-dom/server.browser";
import { App } from "./App.jsx";

export function render(propsJson) {
  return renderToString(<App {...JSON.parse(propsJson)} />);
}
