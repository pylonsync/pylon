/** The part of `ctx.db` that `nextPosition` reads. */
interface Reader {
  query(entity: string, filter: Record<string, unknown>): Promise<Array<Record<string, unknown>>>;
}

/**
 * The position after the last task in a project's column. The caller holds
 * the `project:<id>` lock, so two writes cannot take the same position.
 *
 * It reads the highest position, not the number of tasks: a column whose
 * tasks moved away keeps gaps, and a count would land on a used position.
 */
export async function nextPosition(db: Reader, projectId: string, status: string): Promise<number> {
  const [last] = await db.query("Task", {
    projectId,
    status,
    $order: { position: "desc" },
    $limit: 1,
  });
  const position = Number(last?.position);
  return Number.isFinite(position) ? Math.trunc(position) + 1 : 0;
}
