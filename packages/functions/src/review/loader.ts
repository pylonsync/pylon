// `/_pylon/review-loader.js`, which the runtime adds to every page of an app
// that has review notes on (PYLON_CLOUD_REVIEW). It is a few hundred bytes
// and does nothing for a visitor: only a URL carrying a review pass, or a
// pass this tab already holds, loads the toolbar. It moves the pass from the
// URL into sessionStorage and takes it out of the address bar at once, so
// the pass is not shared with a copied link or kept in history.
//
// `__PYLON_REVIEW_VERSION__` is replaced with the runtime's version when the
// file is served, so a new runtime's toolbar is not read from an old cache.

(() => {
  try {
    const key = "pylon:review-pass";
    const url = new URL(location.href);
    const pass = url.searchParams.get("stack0_review");
    if (pass) {
      sessionStorage.setItem(key, pass);
      url.searchParams.delete("stack0_review");
      history.replaceState(history.state, "", url.pathname + url.search + url.hash);
    } else if (!sessionStorage.getItem(key)) {
      return;
    }
    const script = document.createElement("script");
    script.src = "/_pylon/review.js?v=__PYLON_REVIEW_VERSION__";
    script.defer = true;
    document.head.appendChild(script);
  } catch {
    // Storage off or a strange URL: no review in this tab.
  }
})();
