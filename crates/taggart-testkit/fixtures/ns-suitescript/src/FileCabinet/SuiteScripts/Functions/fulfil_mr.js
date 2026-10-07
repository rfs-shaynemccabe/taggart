/**
 * @NApiVersion 2.1
 * @NScriptType MapReduceScript
 */
define(["../lib/session"], (Session) => {
  const getInputData = () => [];
  const map = (context) => new Session().save(context.value);
  return { getInputData, map };
});
