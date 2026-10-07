// A view: the page it is loaded in holds one view, whose view model is the
// window's. It calls the server through the RESTlet that dispatches.
var viewModel;

function PickViewModel() {
  var self = this;
  var appServiceLocation = "../Functions/picking";
  this.pick = function () {
    return "picked";
  };
  self.collect = function (order) {
    return post({ module: appServiceLocation, command: "collect", data: { order } });
  };
  self.ping = () => post({ module: "../Functions/mobile", command: "keepAlive" });
  self.release = () => post({ module: appServiceLocation, command: "release" });
}

viewModel = new PickViewModel();
