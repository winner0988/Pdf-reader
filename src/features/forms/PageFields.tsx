// A page's form fields over it (B2-09, docs/architecture/forms.md): a text box, check box, radio
// button, drop-down list or list box for each, where the field is. They sit next to the page, not
// inside it (the page is an image to assistive technology, which would hide them). A value is
// sent to the document when the user is done with it (leaves a text box, or picks, or scrolls its
// page away); it is shown as the user made it until the document has it, so that nothing jumps
// back, and the focus stays.

import {
  useEffect,
  useEffectEvent,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ChangeEvent,
  type CSSProperties,
  type KeyboardEvent,
} from "react";

import { hasDraft, useRadioButton, type FieldDrafts } from "@/features/forms/fieldDrafts";
import type { FormSource } from "@/features/forms/source";
import type { FieldScripts } from "@/features/forms/useFormScripts";
import type { PageSize, Rotation } from "@/features/shell/model";
import { rectToBox, type PageBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import type { DocumentId, Edit, FormField } from "@/ipc/generated/contract";

const t = strings.forms;

/**
 * What the user made of a field, until the document has it (or it could not be made). What is being
 * typed is the user's until they leave the field: no answer to an earlier value takes it away.
 */
function useDraft({ field, drafts, snapshot, commit }: ControlProps) {
  const [typed, setTyped] = useState<string | null>(null);
  /** `typed` right now: the field can be removed before it is drawn again. */
  const unsent = useRef<string | null>(null);
  /** What the document has, or is about to have. */
  const draft = drafts.draft(field, snapshot);
  const known = draft ?? field.value;
  const edit = (value: string | null) => {
    unsent.current = value;
    setTyped(value);
  };
  const send = (value: string | null = unsent.current) => {
    edit(null);
    if (value !== null && value !== known) drafts.choose(field, value, commit);
  };
  // A page scrolled far enough away is removed with its fields, which counts as leaving them
  // (#996). React calls no onBlur then: the browser sends the event, but React ignores events
  // while it removes elements. A layout effect, so that the value is on its way before anything
  // else can happen, such as Ctrl+S.
  const removed = useEffectEvent(() => send());
  useLayoutEffect(() => () => removed(), []);
  return {
    shown: typed ?? known,
    /** Whether `shown` is what the user made of it. */
    drafted: typed !== null || draft !== undefined,
    edit,
    /** Gives up what was typed and not sent. */
    clear: () => edit(null),
    /** The user is done: sends the value, unless the document has it, or is about to. */
    send,
  };
}

type PageFieldsProps = {
  drafts: FieldDrafts;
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
  onEdit: (edit: Edit, started?: (doc: DocumentId) => void) => Promise<boolean | void>;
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
  drafts,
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
  const { snapshot } = drafts;
  const [pageFields, setPageFields] = useState<{ fields: FormField[]; snapshot: FieldDrafts["snapshot"] } | null>(null);

  useEffect(() => {
    let current = true;
    const load = () =>
      source.fields(doc, index).then(
        (fields) => {
          // Pages of a group may answer at different times. Each keeps its own snapshot.
          if (!current) return;
          // Several writes can finish before the view catches up. An intermediate
          // page cannot confirm a value sent on a more recent document.
          const latest = snapshot.latest?.()?.doc;
          if (latest !== undefined && latest !== doc && hasDraft(snapshot, fields)) return;
          setPageFields({ fields, snapshot });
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
  }, [source, doc, index, delayMs, snapshot]);

  if (!pageFields || pageFields.fields.length === 0) return null;
  return (
    <div
      data-page-fields={index + 1}
      className="pointer-events-none absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      {pageFields.fields.map((field) => {
        const area = rectToBox(field.rect, page, rotation, box);
        // About two thirds of the field's height, as a form's own text is, within reason.
        const shown = area.height / Math.max(field.rect.y1 - field.rect.y0, 1);
        const fontSize = Math.max(9, Math.min(area.height * 0.66, 14 * shown));
        return (
          <FieldControl
            key={field.id}
            field={field}
            drafts={drafts}
            snapshot={pageFields.snapshot}
            style={{ left: area.left, top: area.top, width: area.width, height: area.height, fontSize }}
            allowed={allowed}
            commit={(value, started) =>
              field.password
                ? Promise.resolve()
                : onEdit({ kind: "setFieldValue", page: index, field: field.id, value }, started)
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
  drafts: FieldDrafts;
  /** The values that had been sent when `field` was listed. */
  snapshot: FieldDrafts["snapshot"];
  field: FormField;
  style: CSSProperties;
  allowed: boolean;
  /** Gives the field `value` in the document; rejects if it could not, `false` as for `onEdit`. */
  commit: (value: string, started?: (doc: DocumentId) => void) => Promise<boolean | void>;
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
function sayScripts({ field, scripts, onScript }: ControlProps) {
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
function TextControl(props: ControlProps) {
  const { field, style, allowed, scripts, passwordValue, passwordCleared = false, onPasswordChange, onPassword } = props;
  const { shown: draftShown, drafted, edit, send, clear } = useDraft(props);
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
    sayScripts(props);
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
function ButtonControl(props: ControlProps) {
  const { field, style, allowed, scripts, drafts } = props;
  const { register, name, tabIndex, focus } = useRadioButton(drafts.buttons, field);
  const { shown, send } = useDraft(props);
  const on = field.onValue ?? "";
  const checked = on !== "" && shown === on;
  const named = describe(field, allowed);
  // Each radio label also identifies its option.
  if (field.kind === "radio" && on !== "") {
    named["aria-label"] = field.label ? t.choice(field.label, on) : on;
  }
  return (
    <input
      {...named}
      type={field.kind === "radio" ? "radio" : "checkbox"}
      // The radio buttons of a group are one stop of Tab, and the arrow keys move between them.
      ref={register}
      name={name}
      tabIndex={tabIndex}
      checked={checked}
      disabled={field.readOnly || !allowed}
      className={`${BASE} border-sky-500/60 accent-sky-600`}
      style={{ ...style, padding: 0 }}
      onFocus={() => {
        focus();
        sayScripts(props);
      }}
      onChange={() => {
        scripts?.changed(field);
        // A radio button is only turned on; a check box is turned either way.
        send(field.kind === "radio" || !checked ? on : "Off");
      }}
    />
  );
}

/** A drop-down list (which may also be typed in) or a list box: sent when the user picks. */
function ChoiceControl(props: ControlProps) {
  const { field, style, allowed, scripts } = props;
  const { shown, drafted, edit, send } = useDraft(props);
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
            sayScripts(props);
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
      onFocus={() => sayScripts(props)}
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
