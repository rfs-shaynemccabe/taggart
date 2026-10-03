/**
 * @NApiVersion 2.1
 * @NModuleScope Public
 */
define([], () => {
  function extendRequire({ require: callerRequire }) {
    function sync(paths) {
      const found = [];
      callerRequire(paths, (...modules) => found.push(...modules));
      return found;
    }

    function lazy(provider) {
      let dependency;
      return new Proxy({}, { get: (_, name) => (dependency ??= provider())[name] });
    }

    return new Proxy(callerRequire, {
      get: (target, name) => (name === "sync" ? sync : name === "lazy" ? lazy : Reflect.get(target, name)),
    });
  }

  return { extendRequire };
});
