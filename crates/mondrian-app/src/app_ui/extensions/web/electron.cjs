// Optional desktop renderer. Only the editor supplies documents over stdin.
// There is no preload, renderer IPC bridge, Node environment or project API.
const { app, BrowserWindow } = require("electron");
const { once } = require("node:events");
const fs = require("node:fs");
const readline = require("node:readline");
app.enableSandbox();
app.disableHardwareAcceleration();
app.commandLine.appendSwitch("force-device-scale-factor", "1");
app.commandLine.appendSwitch("disable-background-networking");
app.on("window-all-closed", () => {});
async function main() {
  await app.whenReady();
  app.dock?.hide();
  const win = new BrowserWindow({
    width: 400, height: 180, show: false, frame: false, useContentSize: true,
    webPreferences: {offscreen: true, partition: "panel", sandbox: true,
      contextIsolation: true, nodeIntegration: false, backgroundThrottling: false,
      devTools: false, webSecurity: true, spellcheck: false}
  });
  const page = win.webContents;
  page.setWindowOpenHandler(() => ({action: "deny"}));
  page.on("will-frame-navigate", event => event.preventDefault());
  page.session.setPermissionCheckHandler(() => false);
  page.session.setPermissionRequestHandler((_wc, _permission, cb) => cb(false));
  page.session.on("will-download", event => event.preventDefault());
  // Some internal navigations commit without a cancellable frame event.
  // Never evaluate a new command or publish a reply from a replacement page.
  let committed = false;
  let replaced = false;
  page.on("did-navigate", () => {
    if (committed) {
      replaced = true;
      setImmediate(() => app.exit(1));
    }
    committed = true;
  });
  async function checkDocument() {
    // A cancelled load can stop without a did-finish-load event. Do not
    // start an evaluation while Chromium is resolving a navigation.
    if (page.isLoadingMainFrame()) await once(page, "did-stop-loading");
    if (!committed || replaced) throw Error("panel document changed");
  }
  let bootstrapURL;
  page.session.webRequest.onBeforeRequest((info, cb) => {
    cb({cancel: info.resourceType !== "mainFrame" || info.url !== bootstrapURL});
  });
  page.on("render-process-gone", () => app.exit(1));
  // Bound the two-frame paint barrier on demand. The static document has
  // no animation loop, and idle panels do not request more snapshots.
  page.setFrameRate(120);
  // The Windows GUI runtime exposes the inherited pipe as fd 0, but
  // process.stdin can be an empty synthetic stream.
  const input = process.platform === "win32"
    ? fs.createReadStream(null, {fd: 0, autoClose: false}) : process.stdin;
  const reader = readline.createInterface({input, terminal: false});
  for await (const line of reader) {
    const request = JSON.parse(line);
    if (Object.hasOwn(request, "document") === committed) throw Error("unexpected panel document");
    if (committed) await checkDocument();
    let bytes;
    let layout = Buffer.alloc(0);
    if (request.size) {
      const [w, h] = request.size;
      win.setContentSize(w, h);
      if (request.document) {
        bootstrapURL = "data:text/html," + encodeURIComponent(request.document);
        await page.loadURL(bootstrapURL);
        bootstrapURL = undefined;
      } else {
        await page.executeJavaScript("window.refresh(" + JSON.stringify(request.update) + ")");
      }
      await page.executeJavaScript("window.afterPaint()");
      layout = Buffer.from(await page.executeJavaScript("JSON.stringify(window.panelButtons())"));
      const image = await page.capturePage(undefined, {stayHidden: true, stayAwake: true});
      const {width, height} = image.getSize();
      if (width !== w || height !== h) throw Error("unexpected bitmap extent");
      bytes = image.toBitmap();
    } else {
      const command = await page.executeJavaScript("window.activate(" + JSON.stringify(request.click) + ")");
      bytes = Buffer.from(command);
    }
    await checkDocument();
    const header = Buffer.from("MWP3........");
    header.writeUInt32LE(bytes.length, 4);
    header.writeUInt32LE(layout.length, 8);
    for (const part of [header, layout, bytes]) {
      if (process.platform === "win32") {
        let offset = 0;
        while (offset < part.length) offset += fs.writeSync(1, part, offset, part.length - offset);
      } else {
        await new Promise((ok, fail) => process.stdout.write(part, e => e ? fail(e) : ok()));
      }
    }
  }
  win.destroy();
  app.quit();
}
main().catch(error => {console.error(error);app.exit(1);});
