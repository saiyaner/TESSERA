import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./index.css";
import App from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { preloadSandboxFixtures } from "./sandbox/runtime";

preloadSandboxFixtures();

const rootEl = document.getElementById("root");
if (!rootEl) {
  throw new Error("TESSERA root container '#root' not found.");
}

createRoot(rootEl).render(
  <StrictMode>
    <ErrorBoundary>
      <App />
    </ErrorBoundary>
  </StrictMode>
);
