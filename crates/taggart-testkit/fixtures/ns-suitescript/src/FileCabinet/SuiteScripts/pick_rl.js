/**
 * @NApiVersion 2.1
 * @NScriptType Restlet
 */
define(["N/runtime", "./lib/require_ext", "require"], (runtime, requireExt, require) => {
  require = requireExt.extendRequire({ require });

  const format = require.lazy(() => require.sync(["./shared/format"])[0]);

  function get() {
    return format.money(runtime.getCurrentScript().getRemainingUsage());
  }

  return { get };
});
