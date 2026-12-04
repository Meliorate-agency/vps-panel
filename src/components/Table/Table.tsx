import styles from "./Table.module.css";

type Row = Record<string, React.ReactNode>;

type Props = {
  columns: { key: string; label: string; width?: string }[];
  rows: Array<Row>;
  rowKey?: (row: Row, index: number) => string | number;
  empty?: string;
  layout?: "auto" | "fixed";
  scrollX?: boolean | "always" | "content";
  maxRows?: number;
};

const ROW_PX = 44;
const HEAD_PX = 37;
const COL_PX = 120;

function minTableWidth(columns: Props["columns"]): number {
  return columns.reduce((sum, c) => {
    const px = c.width?.endsWith("px") ? Number.parseFloat(c.width) : NaN;
    return sum + (Number.isFinite(px) ? px : COL_PX);
  }, 0);
}

export default function Table({
  columns,
  rows,
  rowKey,
  empty = "Nothing here yet.",
  layout = "auto",
  scrollX = false,
  maxRows,
}: Props) {
  if (rows.length === 0) {
    return <div className={styles.empty}>{empty}</div>;
  }
  const capped = maxRows !== undefined && rows.length > maxRows;
  return (
    <div
      className={[
        styles.wrap,
        scrollX === "always" || scrollX === "content"
          ? styles.wrapScrollXAlways
          : scrollX
            ? styles.wrapScrollX
            : "",
        capped ? styles.wrapScrollY : "",
      ]
        .join(" ")
        .trim()}
      style={capped ? { maxHeight: HEAD_PX + ROW_PX * maxRows } : undefined}
    >
      <table
        className={styles.table}
        style={{
          ...(layout === "fixed" ? { tableLayout: "fixed" as const } : null),
          ...(scrollX === "always" ? { minWidth: minTableWidth(columns) } : null),
        }}
      >
        <thead>
          <tr>
            {columns.map((c) => (
              <th key={c.key} style={c.width ? { width: c.width } : undefined}>
                {c.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, i) => (
            <tr key={rowKey ? rowKey(row, i) : i}>
              {columns.map((c) => (
                <td key={c.key}>{row[c.key] ?? <span className={styles.dim}>-</span>}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
