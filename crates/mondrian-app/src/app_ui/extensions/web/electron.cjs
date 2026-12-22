// Optional desktop renderer. Only the editor supplies documents over stdin.
// There is no preload, renderer IPC bridge, Node environment or project API.
const { app, BrowserWindow, protocol } = require("electron");
const { once } = require("node:events");
const fs = require("node:fs");

// The GUI runtime exposes fd 0 even when process.stdin is synthetic.
// Read only until one complete request. A speculative read on the inherited
// Windows pipe can block process exit until the editor closes its writer.
async function* requests() {
  const chunk = Buffer.alloc(64 * 1024);
  const parts = [];
  for (;;) {
    const count = await new Promise((resolve, reject) => {
      fs.read(0, chunk, 0, chunk.length, null, (error, n) => error ? reject(error) : resolve(n));
    });
    if (!count) {
      if (parts.length) throw Error("incomplete panel request");
      return;
    }
    const bytes = chunk.subarray(0, count);
    const end = bytes.indexOf(10);
    if (end < 0) {
      parts.push(Buffer.from(bytes));
      continue;
    }
    if (end !== count - 1) throw Error("overlapping panel requests");
    parts.push(bytes.subarray(0, end));
    const line = (parts.length === 1 ? parts[0] : Buffer.concat(parts)).toString("utf8");
    parts.length = 0;
    yield JSON.parse(line);
  }
}

async function writeParts(parts) {
  for (const part of parts) {
    if (process.platform === "win32") {
      let offset = 0;
      while (offset < part.length) offset += fs.writeSync(1, part, offset, part.length - offset);
    } else {
      await new Promise((ok, fail) => process.stdout.write(part, e => e ? fail(e) : ok()));
    }
  }
}

app.enableSandbox();
// Both supported release lines implement Connection-Allowlist at the
// browser network layer, including WebRTC and preconnection requests.
if (Number(process.versions.chrome.split(".")[0]) < 152) throw Error("panel network isolation unavailable");
protocol.registerSchemesAsPrivileged([{
  scheme: "mondrian-panel", privileges: {standard: true, secure: true, supportFetchAPI: true}
}]);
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
  // The document shares DOM with this world but cannot replace its globals.
  const panelScript = code => page.executeJavaScriptInIsolatedWorld(1000, [{code}]);
  async function snapshot(w, h) {
    // During resize, copying the compositor surface can fail even after RAF.
    // Wait for a fresh frame and recapture once, without replaying any input.
    for (let attempt = 0; ; attempt++) {
      await panelScript("window.afterPaint()");
      await checkDocument();
      try {
        const image = await page.capturePage(undefined, {stayHidden: true, stayAwake: true});
        const {width, height} = image.getSize();
        if (width === w && height === h) return image;
        throw Error("unexpected bitmap extent");
      } catch (error) {
        if (attempt === 1) throw error;
      }
    }
  }
  let bootstrapURL, bootstrapDocument;
  // Serve exactly the host-owned in-memory document. No path resolver, local
  // file source or network proxy can be reached through this scheme.
  page.session.protocol.handle("mondrian-panel", request => {
    if (request.method !== "GET" || request.url !== bootstrapURL || typeof bootstrapDocument !== "string") {
      return new Response("", {status: 403});
    }
    return new Response(bootstrapDocument, {headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Connection-Allowlist": "(); redirects=block; webrtc=block",
      "Cache-Control": "no-store"
    }});
  });
  page.session.webRequest.onBeforeRequest((info, cb) => {
    cb({cancel: info.resourceType !== "mainFrame" || info.url !== bootstrapURL});
  });
  page.on("render-process-gone", () => app.exit(1));
  // Bound the two-frame paint barrier on demand. The static document has
  // no animation loop, and idle panels do not request more snapshots.
  page.setFrameRate(120);
  await writeParts([Buffer.from("MXP2\x06web-ui")]);
  for await (const request of requests()) {
    if (Object.hasOwn(request, "document") === committed ||
        Object.hasOwn(request, "bridge") === committed ||
        (Object.hasOwn(request, "guest") && (committed || typeof request.guest !== "string"))) {
      throw Error("unexpected panel document");
    }
    if (committed) await checkDocument();
    let bytes;
    let layout = Buffer.alloc(0);
    if (Object.hasOwn(request, "probe")) {
      const dirty = await panelScript("window.takeDirty()");
      if (request.probe || dirty) {
        const [w, h] = win.getContentSize();
        const image = await snapshot(w, h);
        layout = Buffer.from(await panelScript("JSON.stringify(window.panelButtons())"));
        bytes = image.toBitmap();
      } else bytes = Buffer.alloc(0);
    } else if (request.size) {
      const [w, h] = request.size;
      win.setContentSize(w, h);
      if (request.document) {
        bootstrapURL = "mondrian-panel://panel/";
        bootstrapDocument = request.document;
        await page.loadURL(bootstrapURL);
        bootstrapURL = bootstrapDocument = undefined;
        await checkDocument();
        // Initialization installs functions and need not yield a value that
        // can be cloned out of the isolated world.
        await panelScript(request.bridge + "\n;void 0");
        if (Object.hasOwn(request, "guest")) {
          // Guest code runs only in the page world, subject to the renderer
          // sandbox and network policy. No isolated bridge globals cross it.
          await page.executeJavaScript(request.guest + "\n;void 0");
        }
      } else {
        await panelScript("window.refresh(" + JSON.stringify(request.update) + ")");
      }
      const image = await snapshot(w, h);
      layout = Buffer.from(await panelScript("JSON.stringify(window.panelButtons())"));
      bytes = image.toBitmap();
    } else if (Object.hasOwn(request, "guest_input")) {
      await panelScript("window.guestInput(" + JSON.stringify(request.guest_input) + ")");
      bytes = Buffer.alloc(0);
    } else {
      const command = await panelScript("window.activate(" + JSON.stringify(request.click) + ")");
      bytes = Buffer.from(command);
    }
    await checkDocument();
    const header = Buffer.from("MWP3........");
    header.writeUInt32LE(bytes.length, 4);
    header.writeUInt32LE(layout.length, 8);
    await writeParts([header, layout, bytes]);
  }
  win.destroy();
  app.quit();
}
main().catch(error => {console.error(error);app.exit(1);});
