// Each run loads what test/unit/<folder>/updateKarmaSettings.js lists.
module.exports = function (config) {
  const settings = { filesToLoad: [], filesToExclude: [] };
  require(`./test/unit/${config.testfolder}/updateKarmaSettings.js`)({ settings });
  config.set({ basePath: "", files: settings.filesToLoad, exclude: settings.filesToExclude });
};
