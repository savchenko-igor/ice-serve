import { createRoot, hydrateRoot } from "react-dom/client";
import { App } from "./App.jsx";

const container = document.getElementById("root");
const props = JSON.parse(document.getElementById("app-props").textContent);

if (container.hasChildNodes()) {
  hydrateRoot(container, <App {...props} />);
} else {
  createRoot(container).render(<App {...props} />);
}
