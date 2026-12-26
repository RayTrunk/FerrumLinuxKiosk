(lines, seconds) => {
  document.getElementById("flk-identify")?.remove();
  const host = document.createElement("div");
  host.id = "flk-identify";
  host.popover = "manual";
  host.style.cssText = "all: initial; position: fixed; inset: auto 0 0 0; width: 100%; box-sizing: border-box; border: 0; padding: 4vh 4vw; background: #0B0F14; color: #F8FAFC; font: 700 min(6vw, 9vh)/1.2 'B612 Mono', 'DejaVu Sans Mono', monospace; pointer-events: none;";
  const root = host.attachShadow({ mode: "closed" });
  lines.forEach((text, i) => {
    const line = document.createElement("div");
    line.textContent = text;
    if (i) line.style.cssText = "font-size: .4em; font-weight: 400; color: #A9B7C9;";
    root.append(line);
  });
  document.documentElement.append(host);
  host.showPopover();
  setTimeout(() => host.remove(), seconds * 1000);
}
