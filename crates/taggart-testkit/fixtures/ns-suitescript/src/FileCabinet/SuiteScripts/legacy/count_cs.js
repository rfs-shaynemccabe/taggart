// A SuiteScript 1.0 client script: its entry point is a global.
function legacy_fieldChanged(type, name) {
  if (name === "custpage_count") {
    return legacy_post(nlapiGetNewRecord());
  }
}

function legacy_validate() {
  return legacy_fieldChanged("edit", "custpage_count") !== false;
}
