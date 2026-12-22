import { afterAll, afterEach, expect, spyOn, test } from "bun:test";
import React from "react";
import { renderToString } from "react-dom/server";
import { SyncEngine } from "@pylonsync/sync";

import { db, getSync, init } from "./db";

const start = spyOn(SyncEngine.prototype, "start").mockResolvedValue(undefined);
const browserWindow = globalThis.window;

function withoutWindow(run: () => void): void {
  Reflect.deleteProperty(globalThis, "window");
  try {
    run();
  } finally {
    globalThis.window = browserWindow;
  }
}

afterEach(() => {
  start.mockClear();
});

afterAll(() => {
  start.mockRestore();
});

function Todos() {
  const { data, loading } = db.useQuery("Todo");
  return <p>{loading ? "loading" : data.length}</p>;
}

test("a server render does not start the sync engine", () => {
  withoutWindow(() => {
    init();
    expect(renderToString(<Todos />)).toBe("<p>loading</p>");
    expect(renderToString(<Todos />)).toBe("<p>loading</p>");
  });
  expect(start).not.toHaveBeenCalled();
});

test("the engine starts once in a browser, also when it was first read without a window", () => {
  withoutWindow(() => {
    init();
    getSync();
  });
  getSync();
  getSync();
  expect(start).toHaveBeenCalledTimes(1);
});

test("a server script can start the engine itself", () => {
  withoutWindow(() => {
    init();
    void db.sync.start();
  });
  expect(start).toHaveBeenCalledTimes(1);
});
