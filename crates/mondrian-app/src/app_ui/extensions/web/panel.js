// This script belongs to the host. Extension markup is inert until copied
// element by element. No URL, handler, style attribute or executable is copied.
(input => {
  'use strict';
  const source = document.createElement("template");
  source.innerHTML = input.html;
  const tags = new Set("main section div span p h1 h2 h3 strong small em ul ol li button output br hr".split(" "));
  const commands = new Map(input.commands.map(c => [c.id, c]));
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
        el.textContent = command.title;
        el.disabled = !command.enabled;
        buttons.set(el, command);
      } else if (name === "data-selection" && tag === "output") {
        el.textContent = input.selection;
      } else throw Error("unsupported panel attribute");
    }
    if (tag === "button" && !buttons.has(el)) throw Error("missing command");
    if (tag !== "button" && tag !== "output") {
      for (const child of node.childNodes) el.append(copy(child, depth + 1));
    }
    return el;
  }
  document.documentElement.lang = input.locale;
  const style = document.createElement("style");
  style.textContent = input.css;
  document.head.append(style);
  for (const child of source.content.childNodes) document.body.append(copy(child, 0));
  const target = ([x, y]) => document.elementFromPoint(x * innerWidth, y * innerHeight)?.closest("button");
  window.activate = ([down, up]) => {
    const el = target(down);
    if (!el || el !== target(up) || !buttons.get(el)?.enabled) return "";
    let command = "";
    el.addEventListener("click", () => command = buttons.get(el).id, {once:true});
    el.click();
    return command;
  };
  requestAnimationFrame(() => requestAnimationFrame(() => { document.title = "ready"; }));
})