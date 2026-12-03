(function () {
  function applyTheme(isLight) {
    document.documentElement.classList.toggle("light-mode", isLight);
    if (document.body) document.body.classList.remove("light-mode");
    try {
      var val = isLight ? "light" : "dark";
      localStorage.setItem("mallen_theme_mode", val);
      localStorage.setItem("w16_theme_mode", val);
      localStorage.setItem("mallen_theme", val);
    } catch (_) {}
    document.querySelectorAll("[data-mallen-theme-btn], #w16-theme-toggle-btn").forEach(function (btn) {
      btn.textContent = isLight ? "Modo Oscuro" : "Modo Claro";
    });
  }

  try {
    var saved = localStorage.getItem("mallen_theme_mode");
    applyTheme(saved === "light");
  } catch (_) {}

  window.toggleMallenTheme = function () {
    applyTheme(!document.documentElement.classList.contains("light-mode"));
  };
  window.toggleW16PureLightMode = window.toggleMallenTheme;

  document.addEventListener("DOMContentLoaded", function () {
    if (document.body) document.body.classList.remove("light-mode");
    applyTheme(document.documentElement.classList.contains("light-mode"));
  });
})();
