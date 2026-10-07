/**
 * @NApiVersion 2.1
 */
define(["N/record"], (record) => {
  class Session {
    #events = [];

    get size() {
      return this.#events.length;
    }

    save(values) {
      return this.#apply(record.create({ type: "customrecord_pick_event", values }));
    }

    #apply(event) {
      this.#events.push(event);
      return event;
    }
  }

  return Session;
});
