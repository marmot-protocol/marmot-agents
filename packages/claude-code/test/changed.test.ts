// Every Claude Code recording, changed at random, through the translator: see `changed.ts`.

import { Translator } from "../src/translate.ts";
import { testChanged } from "./changed.ts";

testChanged(new URL("../../../fixtures/recordings/claude/", import.meta.url), () => {
  const translator = new Translator();
  return {
    feed: (line) => translator.feed(line),
    // Claude Code stops, and then the driver ends the session, and with it the tasks that outlive a stop.
    end: () => [...translator.stopped(), ...translator.closeSession()],
  };
});
