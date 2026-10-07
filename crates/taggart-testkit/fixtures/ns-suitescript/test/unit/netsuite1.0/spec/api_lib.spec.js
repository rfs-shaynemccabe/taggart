describe("legacy_post", function () {
  it("submits the record", function () {
    expect(legacy_post({ id: 7 })).toBe(7);
    expect(nlapiSubmitRecord({})).toBe(1);
  });
});
