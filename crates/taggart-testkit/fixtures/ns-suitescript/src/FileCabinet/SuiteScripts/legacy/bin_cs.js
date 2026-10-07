// Another client script with an entry point of the same name, which
// NetSuite never loads beside count_cs.js, nor beside api_lib.js: its
// record lists no libraries.
function legacy_fieldChanged(type, name) {
  return name === "custpage_bin" && legacy_post(nlapiGetNewRecord());
}

function legacy_validate() {
  return legacy_fieldChanged("edit", "custpage_bin");
}
