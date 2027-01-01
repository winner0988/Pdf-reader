import { useCallback, useState } from "react";

import type { DocumentId, FormField } from "@/ipc/generated/contract";

type Choice = { value: string; token: symbol; sentFrom?: DocumentId };
type Choices = ReadonlyMap<number, Choice>;
type Snapshot = { doc?: DocumentId; choices: Choices };
/** `false`: the document kept the value it had (a script of the form may have put it back). */
type Commit = (value: string, started: (doc: DocumentId) => void) => Promise<boolean | void>;

export type FieldDrafts = ReturnType<typeof useFieldDrafts>;

/** Whether one of these fields had been given a value when `snapshot` was taken. */
export const hasDraft = (snapshot: Snapshot, fields: FormField[]) =>
  fields.some((field) => snapshot.choices.has(field.group));

/**
 * The last value sent for each field, shown until the document has it. After that the document's
 * own value counts for good: an undo must not bring the sent one back. A field has one value for
 * all its controls (`group`), of any kind and also on different pages (#960).
 */
export function useFieldDrafts(session?: number, doc?: DocumentId, latest?: () => { doc: DocumentId } | undefined) {
  const [buttons] = useState(createRadioButtons);
  const [choices, setChoices] = useState<Choices>(() => new Map());
  // A page can mount long after the document changed. Keep the choices at that
  // change, and ignore replies for versions the main process has already left.
  const [base, setBase] = useState({ session, doc, choices, latest });
  if (session !== base.session) {
    const empty: Choices = new Map();
    setChoices(empty);
    setBase({ session, doc, choices: empty, latest });
  } else if (doc !== base.doc) {
    setBase({ session, doc, choices, latest });
  }

  const choose = (field: FormField, value: string, commit: Commit) => {
    const key = field.group;
    const choice = { value, token: Symbol() };
    setChoices((current) => new Map(current).set(key, choice));
    // The queue can start this edit on a later document than the one clicked.
    // A success can arrive even after Undo, so it must not change the draft.
    // Called again when the value is sent once more, on the document that replaced the first.
    const started = (sentFrom: DocumentId) => {
      setChoices((current) => {
        if (current.get(key)?.token !== choice.token) return current;
        return new Map(current).set(key, { ...choice, sentFrom });
      });
    };
    const drop = () => {
      setChoices((current) => {
        if (current.get(key)?.token !== choice.token) return current;
        const next = new Map(current);
        next.delete(key);
        return next;
      });
    };
    // No later document has the value when the field kept its own: the draft ends here.
    void commit(choice.value, started).then((changed) => {
      if (changed === false) drop();
    }, drop);
  };

  const draft = (field: FormField, snapshot: Snapshot) => {
    const key = field.group;
    const choice = choices.get(key);
    if (!choice) return;
    // Only a later document can include this edit or its undo.
    const later = choice.sentFrom !== undefined && choice.sentFrom !== snapshot.doc;
    if (!later || choice !== snapshot.choices.get(key)) return choice.value;
  };

  return { snapshot: base, choose, draft, buttons };
}

type SetPrimary = (primary: boolean) => void;

/**
 * Only one radio with a given HTML name can be checked. One copy of each PDF
 * option joins the native keyboard group. The others show the same value and
 * take its place when focused or when it leaves the screen.
 */
function createRadioButtons() {
  const options = new Map<string, SetPrimary[]>();
  return {
    register(key: string, button: SetPrimary) {
      const copies = options.get(key) ?? [];
      options.set(key, copies);
      copies.push(button);
      button(copies.length === 1);
      return () => {
        const index = copies.indexOf(button);
        copies.splice(index, 1);
        if (copies.length === 0) options.delete(key);
        else if (index === 0) copies[0]!(true);
      };
    },
    focus(key: string, button: SetPrimary) {
      const copies = options.get(key);
      if (!copies) return;
      const index = copies.indexOf(button);
      if (index < 1) return;
      copies[0]!(false);
      copies.splice(index, 1);
      copies.unshift(button);
      button(true);
    },
  };
}

export function useRadioButton(buttons: FieldDrafts["buttons"], field: FormField) {
  const key = field.kind === "radio" && !field.readOnly ? `${field.group}:${field.onValue}` : null;
  const [primary, setPrimary] = useState(false);
  const register = useCallback(
    (node: HTMLInputElement | null) => {
      if (node && key !== null) return buttons.register(key, setPrimary);
    },
    [buttons, key],
  );
  return {
    register,
    name: key !== null && primary ? `field-${field.group}` : undefined,
    tabIndex: key !== null && !primary ? -1 : undefined,
    focus: () => key !== null && buttons.focus(key, setPrimary),
  };
}
