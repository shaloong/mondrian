// This script belongs to the host. Extension markup is inert until copied
// element by element. No URL, handler, style attribute or executable is copied.
(input => {
  'use strict';
  const source = document.createElement("template");
  source.innerHTML = input.html;
  const tags = new Set("main section div span p h1 h2 h3 strong small em ul ol li button output br hr".split(" "));
  const commands = new Map(input.state.commands.map(c => [c.id, c]));
  const outputs = [];
  const buttons = new Map();
  let budget = 256;
  function copy(node, depth) {
    if (--budget < 0 || depth > 16) throw Error("panel too complex");
    if (node.nodeType === Node.TEXT_NODE) return document.createTextNode(node.data);
    const tag = node.localName;
    if (!tags.has(tag) || node.namespaceURI !== "http://www.w3.org/1999/xhtml") {
      throw Error("unsupported panel element");
    }
    const el = document.createElement(tag);
    for (const {name, value} of node.attributes) {
      if (name === "class") el.className = value;
      else if (name === "data-command" && tag === "button") {
        const command = commands.get(value);
        if (!command) throw Error("unknown command");
        el.type = "button";
        buttons.set(el, command);
      } else if (name === "data-selection" && tag === "output") {
        outputs.push(el);
      } else throw Error("unsupported panel attribute");
    }
    if (tag === "button" && !buttons.has(el)) throw Error("missing command");
    if (tag !== "button" && tag !== "output") {
      for (const child of node.childNodes) el.append(copy(child, depth + 1));
    }
    return el;
  }
  const style = document.createElement("style");
  style.textContent = input.css;
  document.head.append(style);
  for (const child of source.content.childNodes) document.body.append(copy(child, 0));
  const target = ([x, y]) => document.elementFromPoint(x * innerWidth, y * innerHeight)?.closest("button");
  // Match the bitmap in viewport coordinates. The editor owns names, focus,
  // enabled state and actions. No DOM-supplied action or label crosses back.
  window.panelButtons = () => {
    const layout = [];
    for (const [el, command] of buttons) {
      if (!command.visible || !el.checkVisibility({checkOpacity:true, checkVisibilityCSS:true})) continue;
      const box = el.getBoundingClientRect();
      const l = Math.max(0, box.left / innerWidth);
      const t = Math.max(0, box.top / innerHeight);
      const r = Math.min(1, box.right / innerWidth);
      const b = Math.min(1, box.bottom / innerHeight);
      if (l < r && t < b && target([(l+r)/2, (t+b)/2]) === el) {
        layout.push([input.state.commands.indexOf(command), [l,t,r,b]]);
      }
    }
    const top = Math.max(0, window.scrollY);
    const root = document.scrollingElement;
    return {buttons: layout, top, limit: Math.max(top, root.scrollHeight - root.clientHeight)};
  };
  window.activate = ([down, up]) => {
    const el = target(down);
    if (!el || el !== target(up) || !buttons.get(el)?.visible || !buttons.get(el).enabled) return "";
    let command = "";
    el.addEventListener("click", () => command = buttons.get(el).id, {once:true});
    el.click();
    return command;
  };
  // The host owns the command list for this activation. Only mutable view
  // values can change. Keep the original elements and hit-test identities.
  const apply = state => {
    if (state.commands.length !== input.state.commands.length) throw Error("command count changed");
    let visibilityChanged = false;
    state.commands.forEach(({id, title, enabled}, i) => {
      const command = input.state.commands[i];
      if (command.id !== id) throw Error("command identity changed");
      command.title = title;
      command.enabled = enabled;
      const visible = state.visible == null || state.visible[i] === true;
      visibilityChanged ||= command.visible !== visible;
      command.visible = visible;
    });
    document.documentElement.lang = state.locale;
    const host = document.getElementById("host");
    if (host.textContent !== state.style) host.textContent = state.style;
    for (const [el, command] of buttons) {
      if (el.textContent !== command.title) el.textContent = command.title;
      el.disabled = !command.enabled || !command.visible;
      if (command.visible) el.style.removeProperty("display");
      else el.style.setProperty("display", "none", "important");
    }
    if (visibilityChanged) window.scrollTo({top: 0, behavior: "instant"});
    for (const el of outputs) {
      if (el.textContent !== state.selection) el.textContent = state.selection;
    }
    // Keep hit testing in sync with the bitmap, including after a style change.
    for (const animation of document.getAnimations()) animation.pause();
  };
  // The host scrolls the viewport in device pixels. An extension cannot
  // defer the move until after the browser has reported its hit rectangles.
  for (const [key, value] of Object.entries({
    overflow: "hidden", "scroll-behavior": "auto", "scroll-snap-type": "none"
  })) document.documentElement.style.setProperty(key, value, "important");
  apply(input.state);
  window.refresh = data => {
    const update = JSON.parse(data);
    if (Object.hasOwn(update, "top")) {
      window.scrollTo({top: update.top, behavior: "instant"});
    } else apply(update);
  };
  // The GTK and Chromium bridges read a composited surface. Offscreen
  // WKWebView snapshots instead force layout without animation callbacks.
  window.afterPaint = () => new Promise(resolve =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))));
})
