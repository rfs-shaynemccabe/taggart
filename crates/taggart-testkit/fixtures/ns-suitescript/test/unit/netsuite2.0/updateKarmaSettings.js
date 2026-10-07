// The SuiteScript 2.x run: RequireJS loads the modules test-main.karma.js
// configures.
function updateKarmaSettings({ settings }) {
  settings.filesToLoad.push(
    ...[
      { pattern: "./src/FileCabinet/SuiteScripts/**/*.js", included: false },
      { pattern: "./test/unit/netsuite2.0/mock/**/*.js", included: false },
      { pattern: "./test/unit/netsuite2.0/spec/**/*.js", included: false },
      { pattern: "./test/unit/netsuite2.0/test-main.karma.js", included: true },
    ]
  );
  settings.filesToExclude.push("./src/FileCabinet/SuiteScripts/legacy/**");
}
