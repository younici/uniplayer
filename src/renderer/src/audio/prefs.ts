import { useSettings } from "@/state/settings";
import * as engine from "./engine";

/** Keeps the engine in step with the Settings screen: crossfade, equalizer, normalization, output device. */
export function initAudioPrefs() {
  let last = "";
  const apply = () => {
    const { crossfade, eq, normalizeVolume, normalizeLevel, outputDevice } = useSettings.getState().prefs;
    const key = JSON.stringify([crossfade, eq, normalizeVolume, normalizeLevel, outputDevice]);
    if (key === last) return;
    last = key;
    engine.setCrossfade(crossfade);
    engine.setEq(eq);
    engine.setNormalization(normalizeVolume, normalizeLevel);
    void engine.setOutput(outputDevice);
  };
  apply();
  useSettings.subscribe(apply);
}
