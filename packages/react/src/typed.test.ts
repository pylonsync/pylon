import { describe, expect, test } from "bun:test";
import { createTypedDb, type AgentDBSchema } from "./typed";

interface Todo {
  id: string;
  title: string;
  status: "open" | "done";
}

interface TestSchema extends AgentDBSchema {
  entities: {
    Todo: Todo;
  };
  functions: {
    createTodo: { input: { title: string }; output: { id: string } };
  };
  queries: {
    todosByStatus: { input: { status: "open" | "done" }; output: Todo[] };
  };
}

describe("createTypedDb", () => {
  test("exposes full parity surface with untyped db", () => {
    const typed = createTypedDb<TestSchema>();
    expect(typeof typed.useQuery).toBe("function");
    expect(typeof typed.useQueryOne).toBe("function");
    expect(typeof typed.useReactiveQuery).toBe("function");
    expect(typeof typed.useMutation).toBe("function");
    expect(typeof typed.useInfiniteQuery).toBe("function");
    expect(typeof typed.useAggregate).toBe("function");
    expect(typeof typed.useSearch).toBe("function");
    expect(typeof typed.useEntity).toBe("function");
    expect(typeof typed.fn).toBe("function");
    expect(typeof typed.streamFn).toBe("function");
    expect(typeof typed.insert).toBe("function");
    expect(typeof typed.update).toBe("function");
    expect(typeof typed.delete).toBe("function");
    expect(typeof typed.uploadFile).toBe("function");
    expect(typeof typed.queueUpload).toBe("function");
    expect(typeof typed.setPresence).toBe("function");
    expect(typeof typed.publishTopic).toBe("function");
    expect(typed.untyped).toBeDefined();
  });
});
