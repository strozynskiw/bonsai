// Query URLs load the same document even on a host without path rewrites.
// Select only a template shipped in this file, before initializing the demos.
const feature = new URLSearchParams(location.search).get("feature");
const template = Array.from(document.querySelectorAll("template[data-feature]")).find(
  (item) => item.dataset.feature === feature,
);
if (template) {
  const page = document.getElementById("page");
  page.replaceChildren(template.content);
  const title = page.querySelector(".crumb").textContent.trim() + " · Bonsai";
  const description = page.querySelector(".hero > p").textContent.trim();
  const canonical = document.querySelector('link[rel="canonical"]');
  canonical.href = new URL("?feature=" + feature, canonical.href).href;
  document.title = title;
  document.querySelector('meta[name="description"]').content = description;
  document.querySelector('meta[property="og:title"]').content = title;
  document.querySelector('meta[property="og:description"]').content = description;
  document.querySelector('meta[property="og:url"]').content = canonical.href;
}
