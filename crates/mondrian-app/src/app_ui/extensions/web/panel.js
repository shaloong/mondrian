// Only host-compiled nodes. Package strings never enter an HTML parser.
(input => {
  'use strict';
  const commands = new Map(input.state.commands.map(c => [c.id, c]));
  const fields = input.state.fields;
  const slots = new Map();
  const ranges = input.state.commands.map(() => []);
  fields.forEach((field, i) => {
    if (field.range) ranges[field.command].push(i);
  });
  const outputs = [];
  function binding(node, command) {
    const slot = fields.findIndex(f => input.state.commands[f.command] === command &&
      (node.kind === "text" ? !f.range : f.range && (node.field == null || f.range.field === node.field)));
    if (slot < 0) throw Error("missing host field");
    return slot;
  }
  const buttons = new Map();
  function build(node) {
    if (typeof node === "string") return document.createTextNode(node);
    const el = document.createElement(node.tag);
    if (node.class !== null) el.className = node.class;
    if (node.tag === "button" || node.tag === "input") {
      const command = commands.get(node.command);
      if (!command) throw Error("missing host command");
      if (node.tag === "input") {
        const slot = binding(node, command);
        slots.set(el, slot);
        if (node.kind === "text") {
          // Geometry only. Editing, paste and composition stay in the native field.
          el.type = "text";
          el.readOnly = true;
          el.autocomplete = "off";
        } else {
          el.type = "range";
          el.min = "0";
          el.max = String(fields[slot].range.steps);
          el.step = "1";
        }
        for (const [key, value] of Object.entries({
          direction: "ltr", "writing-mode": "horizontal-tb", appearance: "auto"
        })) el.style.setProperty(key, value, "important");
      } else el.type = "button";
      buttons.set(el, command);
    } else if (node.tag === "output") {
      if (node.command === null) outputs.push(el);
      else slots.set(el, binding(node, commands.get(node.command)));
    }
    for (const child of node.children) el.append(build(child));
    return el;
  }
  const style = document.createElement("style");
  style.textContent = input.css;
  document.head.append(style);
  for (const child of input.nodes) document.body.append(build(child));
  const hit = ([x, y]) => document.elementFromPoint(x * innerWidth, y * innerHeight);
  const target = point => hit(point)?.closest("button,input,textarea,select");
  const guestIds = new WeakMap();
  let guestControls = new Map();
  let nextGuestId = 1;
  function guestIdentity(element) {
    if (!guestIds.has(element)) {
      if (nextGuestId > 0xFFFFFFFF) throw Error("guest control identities exhausted");
      guestIds.set(element, nextGuestId++);
    }
    return guestIds.get(element);
  }
  let layoutGeneration = 0;
  let generation = 0;
  const bounded = (text, limit) => {
    let bytes = 0;
    let result = "";
    for (const ch of text) {
      const cp = ch.codePointAt(0);
      if (!cp) continue;
      const count = cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
      if (bytes + count > limit) break;
      result += cp >= 0xD800 && cp <= 0xDFFF ? "\uFFFD" : ch;
      bytes += count;
    }
    return result;
  };
  const guestKind = el => {
    if (el.tagName === "BUTTON" || ["button", "submit", "reset"].includes(el.type)) {
      return {kind: "button"};
    }
    if (el.tagName === "INPUT" && el.type === "checkbox") {
      return {kind: "checkbox", checked: el.checked};
    }
    if (el.tagName === "TEXTAREA" || (el.tagName === "INPUT" &&
        ["text", "search", "email", "tel", "url", "number"].includes(el.type))) {
      const value = bounded(el.value, 4096);
      if (value !== el.value) return null;
      return {kind: el.tagName === "TEXTAREA" ? "multiline" : "text", value};
    }
    if (el.tagName === "SELECT" && !el.multiple && el.size <= 1) {
      if (!el.options.length || el.options.length > 32) return null;
      const options = Array.from(el.options, option => ({
        id: guestIdentity(option), label: bounded(option.label, 128), enabled: !option.matches(":disabled")
      }));
      return {kind:"select", selected:options[el.selectedIndex]?.id ?? null, options};
    }
    if (el.tagName === "OUTPUT" || el.getAttribute("role") === "status") {
      const source = el.textContent || "";
      if (!source.trim()) return null;
      let value = bounded(source, 4096);
      if (value !== source) value = bounded(source, 4093) + "…";
      return {kind:"output", value};
    }
    return null;
  };
  const visible = el => el.isConnected && el.checkVisibility({checkOpacity:true, checkVisibilityCSS:true});
  const guestEnabled = el => !el.matches(":disabled") && !el.readOnly && el.getAttribute("aria-disabled") !== "true";
  function guestLayout() {
    const layout = [];
    let interactiveCount = 0;
    let outputCount = 0;
    guestControls = new Map();
    for (const el of document.querySelectorAll("button,input,textarea,select,output,[role=status]")) {
      if (interactiveCount >= 24 && outputCount >= 24) break;
      if (buttons.has(el) || !visible(el)) continue;
      const control = guestKind(el);
      if (!control || (control.kind === "output" ? outputCount : interactiveCount) >= 24) continue;
      const rect = el.getBoundingClientRect();
      const [l,t,r,b] = [rect.left / innerWidth, rect.top / innerHeight,
        rect.right / innerWidth, rect.bottom / innerHeight];
      // Native text fields need their entire visible area. Semantic button
      // and checkbox proxies use the same complete viewport hit rectangle.
      const hits = point => control.kind === "output"
          ? el.contains(hit(point)) && !target(point)
          : target(point) === el;
      if (l < 0 || t < 0 || r > 1 || b > 1 || l >= r || t >= b ||
          !hits([(l+r)/2,(t+b)/2]) ||
          !hits([l+(r-l)*0.05,t+(b-t)*0.05]) ||
          !hits([r-(r-l)*0.05,b-(b-t)*0.05])) continue;
      const id = guestIdentity(el);
      const bounds = [l,t,r,b];
      const label = bounded(el.getAttribute("aria-label") || el.labels?.[0]?.textContent ||
          (control.kind === "button" ? (el.textContent || el.value) : el.placeholder) || "", 256);
      const enabled = control.kind !== "output" && guestEnabled(el);
      layout.push({id,bounds,label,enabled,control});
      if (control.kind === "output") {
        outputCount++;
      } else {
        interactiveCount++;
        guestControls.set(id, {el, bounds, kind:control.kind, enabled});
      }
    }
    // Readouts use spare metadata capacity without displacing input
    // controls. Keep the resulting semantic traversal in DOM order.
    let spare = 24 - interactiveCount;
    layoutGeneration = generation;
    return layout.filter(item => item.control.kind !== "output" || spare-- > 0);
  }
  // Static panels never probe for activity. Guest script may change its own
  // presentation; explicit invalidation also covers a canvas or bitmap that
  // has no observable DOM mutations.
  if (input.dynamic) {
    let dirty = true;
    const invalidate = () => { dirty = true; };
    const observer = new MutationObserver(() => { generation++; invalidate(); });
    observer.observe(document.documentElement, {
      childList: true, subtree: true, attributes: true, characterData: true
    });
    window.addEventListener("mondrian-invalidate", invalidate);
    window.takeDirty = () => {
      // A mounted surface is active in the editor even when its browser
      // window is offscreen. Give guest UI a bounded host-driven frame event
      // instead of depending on the engine's background timer frequency.
      window.dispatchEvent(new Event("mondrian-panel-frame"));
      if (observer.takeRecords().length) {
        generation++;
        invalidate();
      }
      const changed = dirty || document.getAnimations().some(a => a.playState === "running");
      dirty = false;
      return changed;
    };
  }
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
        const index = input.state.commands.indexOf(command);
        if (el.tagName === "INPUT") {
          // Only expose a complete native control.
          if (box.left < 0 || box.top < 0 || box.right > innerWidth || box.bottom > innerHeight ||
              target([l+(r-l)*0.05,(t+b)/2]) !== el || target([r-(r-l)*0.05,(t+b)/2]) !== el) continue;
          layout.push([slots.get(el), [l,t,r,b], true]);
        } else layout.push([index, [l,t,r,b]]);
      }
    }
    const top = Math.max(0, window.scrollY);
    const root = document.scrollingElement;
    const result = {buttons: layout, top, limit: Math.max(top, root.scrollHeight - root.clientHeight)};
    if (input.dynamic) result.guest = guestLayout();
    return result;
  };
  window.activate = ([down, up]) => {
    const el = target(down);
    const control = buttons.get(el);
    if (control) {
      if (el.type !== "button" || el !== target(up) || !control.visible || !control.enabled) return "";
      const id = control.id;
      el.click();
      if (input.dynamic) window.dispatchEvent(new Event("mondrian-invalidate"));
      return id;
    }
    if (input.dynamic) {
      const start = el ?? hit(down);
      const end = target(up) ?? hit(up);
      if (start && start === end && start instanceof HTMLElement && !buttons.has(start)) {
        const published = guestControls.get(guestIds.get(start));
        if (published) {
          const [l,t,r,b] = published.bounds;
          if (published.enabled && [down,up].every(([x,y]) => x>=l && x<=r && y>=t && y<=b)) {
            start.click();
          }
        } else if (generation === layoutGeneration) start.click();
        window.dispatchEvent(new Event("mondrian-invalidate"));
      }
    }
    // A guest-created control can never produce a native command.
    return "";
  };
  if (input.dynamic) {
    window.guestInput = event => {
      const item = guestControls.get(event.id);
      if (!item || !item.enabled || !visible(item.el) || !guestEnabled(item.el)) return "";
      const el = item.el;
      const current = guestKind(el);
      if (!current || current.kind !== item.kind) return "";
      if (event.kind === "activate" && item.kind === "button") el.click();
      else if (event.kind === "checkbox" && item.kind === "checkbox") {
        if (el.checked !== event.checked) el.click();
      } else if (event.kind === "select" && item.kind === "select") {
        const index = current.options.findIndex(option => option.id === event.option && option.enabled);
        if (index >= 0 && el.selectedIndex !== index) {
          el.selectedIndex = index;
          el.dispatchEvent(new Event("input", {bubbles:true}));
          el.dispatchEvent(new Event("change", {bubbles:true}));
        }
      } else if (event.kind === "text" && (item.kind === "text" || item.kind === "multiline")) {
        let value = bounded(event.value, 4096);
        if (el.maxLength >= 0 && value.length > el.maxLength) {
          value = value.slice(0, el.maxLength).replace(/[\uD800-\uDBFF]$/, "");
        }
        if (el.value !== value) {
          el.value = value;
          // Native text events expose only committed text, including IME
          // commits. The browser never receives OS preedit or a clipboard API.
          el.dispatchEvent(new InputEvent("input", {bubbles:true, inputType:"insertText"}));
          el.dispatchEvent(new Event("change", {bubbles:true}));
        }
      }
      return "";
    };
  }
  // The host owns the command list for this activation. Only mutable view
  // values can change. Keep the original elements and hit-test identities.
  const apply = state => {
    if (state.commands.length !== input.state.commands.length) throw Error("command count changed");
    let visibilityChanged = false;
    state.commands.forEach(({id, title, enabled}, i) => {
      const command = input.state.commands[i];
      if (command.id !== id) throw Error("command identity changed");
      const group = ranges[i];
      command.title = group.length === 1 ? title + " · " + state.values[group[0]] : title;
      command.enabled = enabled;
      const visible = state.visible == null || state.visible[i] === true;
      visibilityChanged ||= command.visible !== visible;
      command.visible = visible;
    });
    document.documentElement.lang = state.locale;
    const host = document.getElementById("host");
    if (host.textContent !== state.style) host.textContent = state.style;
    for (const [el, command] of buttons) {
      if (el.type === "button" && el.textContent !== command.title) el.textContent = command.title;
      el.disabled = !command.enabled || !command.visible;
      if (command.visible) el.style.removeProperty("display");
      else el.style.setProperty("display", "none", "important");
    }
    if (visibilityChanged) window.scrollTo({top: 0, behavior: "instant"});
    for (const [el, slot] of slots) {
      const field = state.fields[slot];
      if (!field.range) continue;
      const label = field.label + " · " + state.values[slot];
      if (el.type === "range") {
        el.value = String(state.ticks[slot]);
        el.setAttribute("aria-label", label);
      } else {
        if (el.textContent !== label) el.textContent = label;
        if (input.state.commands[field.command].visible) el.style.removeProperty("display");
        else el.style.setProperty("display", "none", "important");
      }
    }
    for (const el of outputs) {
      if (el.textContent !== state.selection) el.textContent = state.selection;
    }
    // Keep hit testing in sync with the bitmap, including after a style change.
    if (!input.dynamic) for (const animation of document.getAnimations()) animation.pause();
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
