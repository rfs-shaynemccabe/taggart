// A SuiteScript 1.0 library: its functions are globals of each script that
// lists it among its libraries.
function legacy_post(record) {
  return nlapiSubmitRecord(record);
}

String.prototype.legacyPad = function (width) {
  return this.length < width ? " " + this : String(this);
};

if (typeof globalThis.Legacy === "undefined") {
  Object.defineProperty(globalThis, "Legacy", {
    value: {},
    enumerable: false,
  });
}
