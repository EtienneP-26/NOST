// Theme switch and copy buttons. The page works without this file.
(function () {
  const root = document.documentElement;
  root.classList.add("js");
  try { root.dataset.theme = localStorage.getItem("theme") || ""; } catch (e) { /* storage blocked */ }

  /** Switch from the theme on screen to the other one and remember it. */
  function toggleTheme() {
    const system = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
    const next = (root.dataset.theme || system) === "dark" ? "light" : "dark";
    root.dataset.theme = next;
    try { localStorage.setItem("theme", next); } catch (e) { /* storage blocked */ }
  }

  /** Copy the code placed before the button and report the result on it. */
  async function copy(button) {
    try {
      await navigator.clipboard.writeText(button.previousElementSibling.textContent);
      button.textContent = "Copied";
    } catch (e) {
      button.textContent = "Select it";
    }
    setTimeout(() => { button.textContent = "Copy"; }, 2000);
  }

  /** Attach the handlers to the buttons of the page. */
  function wire() {
    document.querySelectorAll(".theme-toggle").forEach((b) => b.addEventListener("click", toggleTheme));
    document.querySelectorAll("button.copy").forEach((b) => b.addEventListener("click", () => copy(b)));
  }

  document.addEventListener("DOMContentLoaded", wire);
})();
