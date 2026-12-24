import styles from "@/components/page.module.css";

export default function ReadFailed({ what }: { what: string }) {
  return (
    <div role="alert" className={styles.error}>
      {what} could not be read right now, so they are not shown here. This does not mean they are
      gone. Reload the page in a moment.
    </div>
  );
}
