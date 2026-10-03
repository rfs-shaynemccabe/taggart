const { formatAmount } = require("../pricing/format.cjs");

function receipt(total) {
  return "Total: " + formatAmount(total);
}

module.exports = { receipt };
