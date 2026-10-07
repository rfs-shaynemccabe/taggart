/**
 * @NApiVersion 2.1
 */
define([], () => {
  function MobileFunction() {
    this.started = Date.now();
  }

  MobileFunction.prototype.keepAlive = function () {
    return true;
  };

  return MobileFunction;
});
