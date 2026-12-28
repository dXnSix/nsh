// Zero-Playwright visual capture reference suite for old `nsh` native gallery (`nsh test --target macos`).
import { open, test } from "nsh/test";

const OUT_DIR = "artifacts-temp/screenshots/strict-port-galleries/macos/nsh";

test("gallery-rs stocks desktop light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.waitFor("Orbex Freight");
  await app.screenshot(`${OUT_DIR}/gallery-blood-stocks-desktop-light.png`);
});

test("gallery-rs stocks desktop dark", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "dark",
  });
  await app.waitFor("Orbex Freight");
  await app.screenshot(`${OUT_DIR}/gallery-blood-stocks-desktop-dark.png`);
});

test("gallery-rs chat desktop light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("label:AI Chat");
  await app.waitFor("How can I help?");
  await app.screenshot(`${OUT_DIR}/gallery-blood-chat-desktop-light.png`);
});

test("gallery-rs styles desktop light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("label:Styles");
  await app.waitFor("Shadows and glow");
  await app.screenshot(`${OUT_DIR}/gallery-blood-styles-desktop-light.png`);
});

test("gallery-rs canvas desktop light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("label:Canvas");
  await app.waitFor("Turbine 3 load");
  await app.screenshot(`${OUT_DIR}/gallery-blood-canvas-desktop-light.png`);
});

test("gallery-rs index phone light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 390,
    height: 844,
    colorScheme: "light",
  });
  await app.waitFor("APPS");
  await app.screenshot(`${OUT_DIR}/gallery-blood-index-phone-light.png`);
});

test("gallery-rs stocks phone light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 390,
    height: 844,
    colorScheme: "light",
  });
  await app.press("label:Stocks");
  await app.waitFor("Orbex Freight");
  await app.screenshot(`${OUT_DIR}/gallery-blood-stocks-phone-light.png`);
});

test("gallery-rs chat phone light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 390,
    height: 844,
    colorScheme: "light",
  });
  await app.press("label:AI Chat");
  await app.waitFor("How can I help?");
  await app.screenshot(`${OUT_DIR}/gallery-blood-chat-phone-light.png`);
});

test("gallery-rs styles phone light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 390,
    height: 844,
    colorScheme: "light",
  });
  await app.press("label:Styles");
  await app.waitFor("Shadows and glow");
  await app.screenshot(`${OUT_DIR}/gallery-blood-styles-phone-light.png`);
});

test("gallery-rs canvas phone light", async () => {
  const app = await open(".", {
    clock: {},
    platform: "macos",
    width: 390,
    height: 844,
    colorScheme: "light",
  });
  await app.press("label:Canvas");
  await app.waitFor("Turbine 3 load");
  await app.screenshot(`${OUT_DIR}/gallery-blood-canvas-phone-light.png`);
});
