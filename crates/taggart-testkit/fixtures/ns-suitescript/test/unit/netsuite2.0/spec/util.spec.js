define(["netsuite/lib/util", "N/record"], function (util, record) {
  describe("round", function () {
    it("rounds to cents", function () {
      expect(util.round(record.load({ id: 1.005 }).id)).toBe("1.01");
    });
  });
});
