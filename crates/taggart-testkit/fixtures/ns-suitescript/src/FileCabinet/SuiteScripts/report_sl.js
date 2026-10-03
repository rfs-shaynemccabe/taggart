/**
 * @NApiVersion 2.1
 * @NScriptType Suitelet
 * @NAmdConfig /SuiteScripts/amd.json
 */
define(["N/ui/serverWidget", "moment", "lodash"], function (serverWidget, moment, _) {
  function onRequest(context) {
    var form = serverWidget.createForm({ title: "Report " + moment().format() });
    context.response.writePage(form);
  }

  return { onRequest: onRequest };
});
