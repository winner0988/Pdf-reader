// A page's form fields over it (B2-09, docs/architecture/forms.md): a text box, check box, radio
// button, drop-down list or list box for each, where the field is. They sit next to the page, not
// inside it (the page is an image to assistive technology, which would hide them). A value is
// sent to the document when the user is done with it (leaves a text box, or picks); it is shown as
// the user made it until the document has it, so that nothing jumps back, and the focus stays.

import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ChangeEvent,
  type CSSProperties,
  type KeyboardEvent,
} from "react";

import type { FormSource } from "@/features/forms/source";
import type { FieldScripts } from "@/features/forms/useFormScripts";
import type { PageSize, Rotation } from "@/features/shell/model";
import { rectToBox, type PageBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import type { DocumentId, Edit, FormField } from "@/ipc/generated/contract";

const t = strings.forms;

/** A value on its way to the document. */
type Sent = {
  value: string;
  /** The field as it was listed when the value was sent. */
  field: FormField;
  /** The document has the value: it is shown until the document's new list of fields is here. */
  settled: boolean;
};

/**
 * What the user made of a field, until the document has it (or it could not be made). What is
 * being typed (`typed`) is the user's until they leave the field: no answer to a value sent
 * before, and no value that the field gets from elsewhere, takes it away. `current`: `field` is
 * from the list of the document shown. `leaving` gets what was not sent when the field goes away
 * under the user.
 */
function useDraft(
  field: FormField,
  current: boolean,
  commit: (value: string) => Promise<boolean | void>,
  leaving?: (value: string) => void,
) {
  const [typed, setTyped] = useState<string | null>(null);
  const [sent, setSent] = useState<Sent | null>(null);
  // The document's own value takes over for good: an undo must not bring the sent one back.
  if (sent?.settled && current && (field !== sent.field || field.value === sent.value)) setSent(null);
  /** What the document has, or is about to have. */
  const known = sent?.value ?? field.value;
  const leave = useRef(() => {});
  useLayoutEffect(() => {
    leave.current = () => {
      if (typed !== null && typed !== known) leaving?.(typed);
    };
  });
  useLayoutEffect(() => () => leave.current(), []);
  return {
    shown: typed ?? known,
    /** Whether `shown` is what the user made of it. */
    drafted: typed !== null || sent !== null,
    edit: (value: string) => setTyped(value),
    /** Gives up what was typed and not sent. */
    clear: () => setTyped(null),
    /** The user is done: sends `value`, unless the document has it, or is about to. */
    send: (value: string | null = typed) => {
      setTyped(null);
      if (value === null || value === known) return;
      const mine: Sent = { value, field, settled: false };
      setSent(mine);
      // An answer is only about its own value, not about a later one.
      const settle = (next: Sent | null) => setSent((now) => (now === mine ? next : now));
      // `false`: the document kept its own value.
      commit(value).then(
        (changed) => settle(changed === false ? null : { ...mine, settled: true }),
        () => settle(null),
      );
    },
  };
}

/** Sends what is being typed when the file goes away with its worker (#908): it is kept for the file. */
const keepWhenGone = (commit: ControlProps["commit"], scripts: FieldScripts | undefined) => (value: string) => {
  if (scripts?.fileGone()) commit(value).catch(() => {});
};

type PageFieldsProps = {
  source: FormSource;
  doc: DocumentId;
  index: number;
  page: PageSize;
  rotation: Rotation;
  box: PageBox;
  left: number;
  delayMs: number;
  /** The author allows filling in forms (MVP-19): without it the fields are only shown. */
  allowed: boolean;
  /**
   * Changes the document; rejects if it could not. `false`: the field has the value it had
   * before (a script of the form may have put it back).
   */
  onEdit: (edit: Edit) => Promise<boolean | void>;
  /** The user entered a field that has scripts: they are not run. */
  onScript: () => void;
  /** The form's scripts (#908); without them none run. */
  scripts?: FieldScripts;
  /** Per-tab values typed into password fields: never sent to the worker or saved (#864). */
  passwordValues?: ReadonlyMap<number, string>;
  /** Whether "Clear form" cleared password field inputs in this tab (#864). */
  passwordCleared?: boolean;
  /** Updates a password field's tab-local input value (#864). */
  onPasswordChange?: (field: number, value: string) => void;
  /** The user entered a password field: its value will not be saved to the file (#864). */
  onPassword?: () => void;
};

export function PageFields({
  source,
  doc,
  index,
  page,
  rotation,
  box,
  left,
  delayMs,
  allowed,
  onEdit,
  onScript,
  scripts,
  passwordValues,
  passwordCleared = false,
  onPasswordChange,
  onPassword,
}: PageFieldsProps) {
  // The fields of the last document that answered: an edit gives the document a new id, and the
  // box the user is in must stay where it is until the new list arrives.
  const [{ of, fields }, setListed] = useState<{ of?: DocumentId; fields: FormField[] }>({ fields: [] });

  useEffect(() => {
    let current = true;
    const load = () =>
      source.fields(doc, index).then(
        (answer) => {
          if (current) setListed({ of: doc, fields: answer });
        },
        // No fields is better than an error for what is only an aid: the page is still there.
        () => {},
      );
    // Like renders: pages that only flash by during a fast scroll are not asked.
    const timer = delayMs > 0 ? window.setTimeout(load, delayMs) : undefined;
    if (timer === undefined) void load();
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [source, doc, index, delayMs]);

  if (fields.length === 0) return null;
  return (
    <div
      data-page-fields={index + 1}
      className="pointer-events-none absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      {fields.map((field) => {
        const area = rectToBox(field.rect, page, rotation, box);
        // About two thirds of the field's height, as a form's own text is, within reason.
        const shown = area.height / Math.max(field.rect.y1 - field.rect.y0, 1);
        const fontSize = Math.max(9, Math.min(area.height * 0.66, 14 * shown));
        return (
          <FieldControl
            key={field.id}
            field={field}
            current={of === doc}
            style={{ left: area.left, top: area.top, width: area.width, height: area.height, fontSize }}
            allowed={allowed}
            commit={(value) =>
              field.password ? Promise.resolve() : onEdit({ kind: "setFieldValue", page: index, field: field.id, value })
            }
            onScript={onScript}
            scripts={scripts}
            passwordValue={field.password ? passwordValues?.get(field.id) : undefined}
            passwordCleared={passwordCleared}
            onPasswordChange={onPasswordChange}
            onPassword={onPassword}
          />
        );
      })}
    </div>
  );
}

type ControlProps = {
  field: FormField;
  /** `field` is from the list of the document shown, not of an earlier one. */
  current: boolean;
  style: CSSProperties;
  allowed: boolean;
  /** Gives the field `value` in the document; rejects if it could not, `false` as for `onEdit`. */
  commit: (value: string) => Promise<boolean | void>;
  onScript: () => void;
  scripts?: FieldScripts;
  passwordValue?: string;
  passwordCleared?: boolean;
  onPasswordChange?: (field: number, value: string) => void;
  onPassword?: () => void;
};

// Opaque: the page is drawn with its form fields (docs/architecture/rendering.md), and a control
// that let them show through would be read over a second copy of its own text.
const BASE =
  "pointer-events-auto absolute box-border border bg-sky-50 text-neutral-900 outline-offset-1 " +
  "focus-visible:outline-2 focus-visible:outline-primary disabled:bg-neutral-100 disabled:text-neutral-500 " +
  "read-only:bg-neutral-100";

/** What every control says about its field, to the screen reader and the mouse. */
function describe(field: FormField, allowed: boolean) {
  return {
    "aria-label": field.label ?? undefined,
    "aria-required": field.required || undefined,
    title: !allowed
      ? t.notAllowed
      : field.readOnly
        ? t.readOnly
        : field.password
          ? t.passwordNotSaved
          : (field.label ?? undefined),
    "data-field": field.kind,
    "data-script": field.hasScript || undefined,
  };
}

/** Says that a field's scripts do not run, unless they do or can be turned on. */
function sayScripts(field: FormField, scripts: FieldScripts | undefined, onScript: () => void) {
  if (field.hasScript && !scripts?.handles(field)) onScript();
}

/**
 * What a box that is typed in shows: the value while the user is in it, and otherwise what the
 * form's format script made of it (`40.00` for `40`).
 */
function useFormatted(field: FormField, locked: boolean, draft: { shown: string; drafted: boolean }) {
  const [focused, setFocused] = useState(false);
  const formatted = !draft.drafted && (!focused || locked) ? (field.shown ?? draft.shown) : draft.shown;
  return { formatted, setFocused };
}

function FieldControl(props: ControlProps) {
  switch (props.field.kind) {
    case "text":
      return <TextControl {...props} />;
    case "checkbox":
    case "radio":
      return <ButtonControl {...props} />;
    case "combo":
    case "list":
      return <ChoiceControl {...props} />;
  }
}

/** A text field: sent when the user leaves it, or presses Enter (Ctrl+Enter in several lines). */
function TextControl({
  field,
  current,
  style,
  allowed,
  commit,
  onScript,
  scripts,
  passwordValue,
  passwordCleared = false,
  onPasswordChange,
  onPassword,
}: ControlProps) {
  const { shown: draftShown, drafted, edit, send, clear } = useDraft(
    field,
    current,
    commit,
    keepWhenGone(commit, scripts),
  );
  const { formatted, setFocused } = useFormatted(field, field.readOnly || !allowed, { shown: draftShown, drafted });
  const [localPassword, setLocalPassword] = useState<string | null>(null);
  // Escape gives the draft up: leaving the box then sends nothing.
  const discarding = useRef(false);
  const passwordBeforeFocus = useRef("");
  const shown = field.password
    ? onPasswordChange
      ? (passwordValue ?? (passwordCleared ? "" : field.value))
      : (localPassword ?? (passwordCleared ? "" : field.value))
    : draftShown;
  const missing = field.required && shown === "";
  const attributes = {
    ...describe(field, allowed),
    value: field.password ? shown : formatted,
    readOnly: field.readOnly || !allowed,
    maxLength: field.maxLen ?? undefined,
    autoComplete: "off",
    spellCheck: false,
    "aria-invalid": missing || undefined,
    className: `${BASE} ${missing ? "border-red-500" : "border-sky-500/60"} px-1`,
    style,
  };
  const onChange = (event: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => {
    if (field.password) {
      if (onPasswordChange) onPasswordChange(field.id, event.target.value);
      else setLocalPassword(event.target.value);
      return;
    }
    edit(event.target.value);
    scripts?.changed(field);
  };
  const onFocus = () => {
    if (field.password) {
      passwordBeforeFocus.current = shown;
      if (allowed && !field.readOnly) onPassword?.();
      return;
    }
    setFocused(true);
    sayScripts(field, scripts, onScript);
  };
  const onBlur = () => {
    if (field.password) {
      if (discarding.current) {
        discarding.current = false;
        if (onPasswordChange) onPasswordChange(field.id, passwordBeforeFocus.current);
        else setLocalPassword(passwordBeforeFocus.current);
      }
      return;
    }
    setFocused(false);
    if (discarding.current) {
      discarding.current = false;
      clear();
    } else {
      send();
    }
  };
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => {
    if (event.key === "Escape") {
      discarding.current = true;
      event.currentTarget.blur();
    } else if (event.key === "Enter" && (field.password || !field.multiline || event.ctrlKey)) {
      event.currentTarget.blur();
    }
  };
  return field.multiline && !field.password ? (
    <textarea
      {...attributes}
      className={`${attributes.className} resize-none py-0.5 leading-tight`}
      onChange={onChange}
      onFocus={onFocus}
      onBlur={onBlur}
      onKeyDown={onKeyDown}
    />
  ) : (
    <input
      {...attributes}
      type={field.password ? "password" : "text"}
      onChange={onChange}
      onFocus={onFocus}
      onBlur={onBlur}
      onKeyDown={onKeyDown}
    />
  );
}

/** A check box or a radio button: sent at once. */
function ButtonControl({ field, current, style, allowed, commit, onScript, scripts }: ControlProps) {
  const { shown, send } = useDraft(field, current, commit);
  const on = field.onValue ?? "";
  const checked = on !== "" && shown === on;
  const named = describe(field, allowed);
  // Every button of a group has the group's name: each says which choice it is.
  if (field.kind === "radio" && on !== "") {
    named["aria-label"] = field.label ? t.choice(field.label, on) : on;
  }
  return (
    <input
      {...named}
      type={field.kind === "radio" ? "radio" : "checkbox"}
      // The radio buttons of a group are one stop of Tab, and the arrow keys move between them.
      name={field.kind === "radio" ? `field-${field.group}` : undefined}
      checked={checked}
      disabled={field.readOnly || !allowed}
      className={`${BASE} border-sky-500/60 accent-sky-600`}
      style={{ ...style, padding: 0 }}
      onFocus={() => sayScripts(field, scripts, onScript)}
      onChange={() => {
        // A radio button is only turned on; a check box is turned either way.
        const next = field.kind === "radio" || !checked ? on : "Off";
        scripts?.changed(field);
        send(next);
      }}
    />
  );
}

/** A drop-down list (which may also be typed in) or a list box: sent when the user picks. */
function ChoiceControl({ field, current, style, allowed, commit, onScript, scripts }: ControlProps) {
  const { shown, drafted, edit, send } = useDraft(field, current, commit, keepWhenGone(commit, scripts));
  const listId = useId();
  const locked = field.readOnly || !allowed;
  const { formatted, setFocused } = useFormatted(field, locked, { shown, drafted });
  if (field.kind === "combo" && field.editable) {
    return (
      <>
        <input
          {...describe(field, allowed)}
          type="text"
          list={listId}
          value={formatted}
          readOnly={locked}
          autoComplete="off"
          spellCheck={false}
          className={`${BASE} border-sky-500/60 px-1`}
          style={style}
          onFocus={() => {
            setFocused(true);
            sayScripts(field, scripts, onScript);
          }}
          onChange={(event) => {
            edit(event.target.value);
            scripts?.changed(field);
          }}
          onBlur={() => {
            setFocused(false);
            send();
          }}
          onKeyDown={(event) => event.key === "Enter" && event.currentTarget.blur()}
        />
        <datalist id={listId}>
          {field.options.map((option) => (
            <option key={option.value} value={option.value} label={option.label} />
          ))}
        </datalist>
      </>
    );
  }
  return (
    <select
      {...describe(field, allowed)}
      value={shown}
      size={field.kind === "list" ? Math.max(2, Math.min(field.options.length, 8)) : undefined}
      disabled={locked}
      className={`${BASE} border-sky-500/60 px-0.5`}
      style={style}
      onFocus={() => sayScripts(field, scripts, onScript)}
      onChange={(event) => {
        scripts?.changed(field);
        send(event.target.value);
      }}
    >
      {!field.options.some((option) => option.value === shown) && <option value={shown}>{shown}</option>}
      {field.options.map((option) => (
        <option key={option.value} value={option.value}>
          {option.label}
        </option>
      ))}
    </select>
  );
}
