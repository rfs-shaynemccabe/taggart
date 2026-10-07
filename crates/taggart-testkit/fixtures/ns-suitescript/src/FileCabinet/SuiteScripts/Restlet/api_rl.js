/**
 * @NApiVersion 2.1
 * @NScriptType Restlet
 */
define(["require"], (require) => {
  function post(data) {
    let method = null;
    require([data.module], (module) => {
      const target = typeof module === "function" ? new module() : module;
      method = target[data.command].bind(target);
    });
    return method(data.data);
  }

  return { post };
});
