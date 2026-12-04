import { useActionState, useCallback, useReducer, useRef, type RefObject } from "react";

function isOk(result: unknown): boolean {
  return typeof result === "object" && result !== null && (result as { ok?: unknown }).ok === true;
}

export function useFormActionState<S>(
  action: (prev: Awaited<S>, fd: FormData) => Promise<S>,
  initial: Awaited<S>,
  formRef?: RefObject<HTMLFormElement | null>,
) {
  const succeeded = useRef(false);
  const [, rerender] = useReducer((n: number) => n + 1, 0);
  const [state, formAction, pending] = useActionState<S, FormData>(async (prev, fd) => {
    succeeded.current = false;
    const result = await action(prev, fd);
    succeeded.current = isOk(result);
    return result;
  }, initial);

  const ref = useCallback(
    (form: HTMLFormElement | null) => {
      if (formRef) formRef.current = form;
      if (!form) return;
      const onReset = (e: Event) => {
        if (!succeeded.current) {
          e.preventDefault();
          return;
        }
        queueMicrotask(rerender);
      };
      form.addEventListener("reset", onReset);
      return () => {
        form.removeEventListener("reset", onReset);
        if (formRef) formRef.current = null;
      };
    },
    [formRef],
  );

  return [state, formAction, pending, ref] as const;
}
