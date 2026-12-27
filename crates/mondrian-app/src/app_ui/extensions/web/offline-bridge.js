// Test fixture: communicate with the page solely through the shared DOM.
// Page globals deliberately shadow these functions in the other world.
window.panelButtons = () => ({buttons: [], top: 0, limit: 0});
window.afterPaint = () => Promise.resolve(true);
window.activate = points => {
  const root = document.documentElement;
  root.setAttribute("data-probe-x", String(points[0][0]));
  root.removeAttribute("data-probe-result");
  document.dispatchEvent(new Event("mondrian-offline-probe"));
  return root.getAttribute("data-probe-result") ?? "pending";
};
