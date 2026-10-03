/**
 * @NApiVersion 2.1
 * @NScriptType ClientScript
 */
define(["N/currentRecord"], function (currentRecord) {
  function pageInit() {
    require(["/SuiteScripts/shared/format"], function (format) {
      var total = currentRecord.get().getValue({ fieldId: "total" });
      console.log(format.money(total));
    });
  }

  return { pageInit: pageInit };
});
