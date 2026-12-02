// Every page loads this so a section it cannot build raises the same page-wide alert.
(() => {
  let failures = 0;
  const rows = new Map();
  const style = document.createElement("style");
  style.textContent =
    ".section-alert { background: var(--debt-bg, #fef3e2); border: 1px solid var(--crit, #dc2626); border-radius: 6px; padding: 10px 14px; margin: 0 0 12px; }" +
    ".section-alert-link { color: var(--crit, #dc2626); display: block; line-height: 1.6; }" +
    ".section-failed { color: var(--crit, #dc2626); background: var(--debt-bg, #fef3e2); border: 1px solid var(--crit, #dc2626); border-radius: 6px; padding: 12px; }";
  document.head.append(style);
  const box = () => {
    let b = document.getElementById("section-alert");
    if (b) return b;
    b = document.createElement("div");
    b.className = "section-alert";
    b.id = "section-alert";
    b.hidden = true;
    const host = document.querySelector("main") || document.body;
    host.prepend(b);
    return b;
  };
  // A redraw or recovery detaches the failed node, so its row goes with it.
  const prune = () => {
    for (const [node, row] of rows) {
      if (node.isConnected) continue;
      const b = row.parentNode;
      row.remove();
      rows.delete(node);
      if (b && !b.querySelector(".section-alert-row")) b.hidden = true;
    }
  };
  if (globalThis.MutationObserver) {
    new MutationObserver(() => rows.size && prune()).observe(document, { childList: true, subtree: true });
  }
  // Marks `node` as a failed section and links to it from the banner; `open` reveals it first.
  globalThis.sectionFailed = (node, text, { href, open, alertBox } = {}) => {
    node.classList.add("section-failed");
    if (!node.id) node.id = `section-failed-${++failures}`;
    const a = document.createElement("a");
    a.className = "section-alert-link";
    a.textContent = text;
    a.href = href || `#${node.id}`;
    a.addEventListener("click", () => {
      if (open) open();
      if (node.scrollIntoView) node.scrollIntoView();
    });
    const row = document.createElement("div");
    row.className = "section-alert-row";
    row.append(a);
    const b = alertBox || box();
    b.append(row);
    b.hidden = false;
    rows.set(node, row);
    return node;
  };
})();
