describe("pick", function () {
  it("picks", function () {
    viewModel = new PickViewModel();
    expect(viewModel.pick()).toBe("picked");
  });
});
