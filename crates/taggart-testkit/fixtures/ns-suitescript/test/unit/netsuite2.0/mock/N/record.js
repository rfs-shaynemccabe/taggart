define([], function () {
  return {
    Type: { SALES_ORDER: "salesorder" },
    load: function (options) {
      return { id: options.id, setValue: function () {} };
    },
  };
});
