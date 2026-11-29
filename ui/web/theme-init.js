(() => {
  "use strict";
  try {
    const saved = window.localStorage.getItem("heritage.vfp.theme");
    if (saved === "classic" || saved === "modern") {
      document.documentElement.dataset.theme = saved;
    }
  } catch {
    // Keep the default theme declared on <html> when storage is unavailable.
  }
})();
