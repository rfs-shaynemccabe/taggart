/**
 * @NApiVersion 2.1
 * @NModuleScope Public
 */
define(function (require, exports, module) {
  var format = require("../shared/format");

  exports.round = function (value) {
    return format.money(Math.round(value * 100) / 100);
  };
});
