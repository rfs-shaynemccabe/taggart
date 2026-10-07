// A client script that keeps its functions in a closure and publishes its
// entry point on the global object. No record of the project deploys it.
(function (global) {
  global.legacy_fieldChanged = legacy_fieldChanged;

  function legacy_fieldChanged(type, name) {
    Object.defineProperty(global, "lastField", { value: String(name), writable: true });
    return legacy_post(nlapiGetNewRecord());
  }
})(this);
