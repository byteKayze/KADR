"use strict";
const views = document.querySelectorAll(".view-tab");
for (const tab of views) {
  tab.addEventListener("click", () => {
    for (const other of views) {
      const active = other === tab;
      other.setAttribute("aria-pressed", String(active));
      document.getElementById(other.getAttribute("aria-controls")).hidden = !active;
    }
  });
}
const copy = document.getElementById("copy-hash");
const status = document.getElementById("copy-status");
const text = document.getElementById("checksum");
if (copy && status && text && navigator.clipboard) {
  copy.hidden = false;
  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(text.textContent.trim());
      status.textContent = "Контрольная сумма скопирована.";
    } catch {
      status.textContent = "Выдели и скопируй значение вручную.";
    }
  });
}
