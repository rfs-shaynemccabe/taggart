/**
 * @NApiVersion 2.1
 */
define(["N/task", "./mobile"], (task, MobileFunction) => {
  class PickingFunction extends MobileFunction {
    collect({ order }) {
      return task.create({ taskType: task.TaskType.MAP_REDUCE, scriptId: "customscript_fulfil_mr", params: { order } }).submit();
    }
  }

  return PickingFunction;
});
