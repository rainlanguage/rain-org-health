// Every page loads this so a section it cannot build raises the same page-wide alert.
(() => {
  let failures = 0;
  const box = () => {
    let b = document.getElementById("section-alert");
    if (b) return b;
    const style = document.createElement("style");
    style.textContent =
      ".section-alert { background: var(--debt-bg, #fef3e2); border: 1px solid var(--crit, #dc2626); border-radius: 6px; padding: 10px 14px; margin: 0 0 12px; }" +
      ".section-alert-link { color: var(--crit, #dc2626); display: block; line-height: 1.6; }";
    document.head.append(style);
    b = document.createElement("div");
    b.className = "section-alert";
    b.id = "section-alert";
    b.hidden = true;
    const host = document.querySelector("main") || document.body;
    host.prepend(b);
    return b;
  };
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
    return node;
  };
})();
