// The SuiteScript 1.0 run: the libraries, with mocks of the NetSuite API in
// their global scope.
function updateKarmaSettings({ settings }) {
  settings.filesToLoad.push({ pattern: "./test/unit/netsuite1.0/mock/*.js", included: true });
  settings.filesToLoad.push({ pattern: "./src/FileCabinet/SuiteScripts/legacy/*.js", included: true });
  settings.filesToLoad.push({ pattern: "./test/unit/netsuite1.0/spec/**/*.spec.js", included: true });
  settings.filesToExclude.push("./src/FileCabinet/SuiteScripts/legacy/!(api_lib).js");
}
