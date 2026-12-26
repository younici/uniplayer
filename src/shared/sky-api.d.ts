import type { SkyBridge } from "./ipc";

declare global {
  interface Window {
    sky?: SkyBridge;
  }
}
