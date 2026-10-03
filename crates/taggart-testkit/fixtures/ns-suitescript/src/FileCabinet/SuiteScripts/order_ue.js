/**
 * @NApiVersion 2.1
 * @NScriptType UserEventScript
 */
define(["N/record", "N/search", "./lib/util"], function (record, search, util) {
  function afterSubmit(context) {
    // define(["./not/a/dependency"]) in a comment is not read.
    var order = record.load({ type: record.Type.SALES_ORDER, id: context.newRecord.id });
    var open = search.create({ type: "salesorder", filters: [["status", "anyof", "open"]] });
    order.setValue({ fieldId: "memo", value: util.round(open.runPaged().count) });
  }

  return { afterSubmit: afterSubmit };
});
