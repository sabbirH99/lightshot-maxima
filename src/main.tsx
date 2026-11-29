import React from "react";
import ReactDOM from "react-dom/client";
import { getCurrentWindow } from "@tauri-apps/api/window";
import Overlay from "./Overlay";
import Settings from "./Settings";
import RecBar from "./RecBar";
import RecFx from "./RecFx";
import RecOutline from "./RecOutline";
import Toast from "./Toast";
import "./styles.css";

async function start() {
  // plain-browser preview of the UI during development only
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) await import("./devmock");

  const label = getCurrentWindow().label;
  document.body.dataset.view = label;

  const View = () => {
    switch (label) {
      case "overlay":
        return <Overlay />;
      case "recbar":
        return <RecBar />;
      case "toast":
        return <Toast />; // "saved" notice, bottom right
      case "rec-fx":
        return <RecFx />; // click ripples and highlight boxes, part of the video
      case "rec-outline":
        return <RecOutline />; // red inset glow around the recorded region
      default:
        return <Settings />;
    }
  };

  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <View />
    </React.StrictMode>
  );
}

void start();
