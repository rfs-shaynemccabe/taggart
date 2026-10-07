require.config({
  baseUrl: "/base",
  paths: {
    N: "/base/test/unit/netsuite2.0/mock/N",
    netsuite: "/base/src/FileCabinet/SuiteScripts",
  },
  deps: Object.keys(window.__karma__.files).filter((f) => /\.spec\.js$/.test(f)),
  callback: window.__karma__.start,
});
