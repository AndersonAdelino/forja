import React from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./styles.css";

// Animations pause on `data-hidden`. WebView2 keeps calling a minimized page visible, so the
// window is asked too.
const appWindow = getCurrentWindow();
let minimized = false;
const sync = () => {
  document.documentElement.dataset.hidden = String(document.hidden || minimized);
};
document.addEventListener("visibilitychange", sync);
void appWindow.onResized(() => void appWindow.isMinimized().then((value) => {
  minimized = value;
  sync();
}));

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
