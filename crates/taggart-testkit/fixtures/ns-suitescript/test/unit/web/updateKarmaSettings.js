// The views' run: every view on one page.
function updateKarmaSettings({ settings }) {
  settings.filesToLoad.push({ pattern: "./web/Views/*.js", included: true });
  settings.filesToLoad.push({ pattern: "./test/unit/web/spec/**/*.spec.js", included: true });
}
