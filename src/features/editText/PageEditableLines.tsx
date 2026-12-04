// "Edit text" (B7-13, #750, ADR 0036, docs/architecture/edit-page-text.md): over a page, a button
// for every line of text the page lists, in reading order. Activating one opens `InlineTextEditor`
// in plain-text mode over the line, one line at a time. Enter gets the new words ready
// (`prepare_text_line`: in the line's own font, or an installed one) and puts them in its place at
// once, unless the editor has something to say first: another font stands in for the line's own
// ("已替代", and the user may choose another), its licence allows viewing and printing only, or the
// words come out longer than the line. Then Enter again puts them in. A line that cannot be edited
// says why instead.

import { Fragment, useEffect, useId, useLayoutEffect, useRef, useState } from "react";

import {
  InlineTextEditor,
  type InlineTextEditorHandle,
} from "@/features/annotations/InlineTextEditor";
import { KEEP_EDITING } from "@/features/annotations/textBox";
import { lineProblem, lineText, notesOn, validateLineText } from "@/features/editText/model";
import type { PageSize, Rotation } from "@/features/shell/model";
import { rectToBox, type PageBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import type {
  DocumentId,
  EditableLine,
  EditableLineRefusal,
  EditableLinesPage,
  FontId,
  FontInfo,
  PreparedTextLine,
  Rotation as ContractRotation,
  TextBoxModelId,
} from "@/ipc/generated/contract";
import { cn } from "@/lib/utils";

const t = strings.editText;

/** The editor's text is shown at the line's size, within what can still be read and typed. */
const MIN_EDITOR_SIZE_PT = 6;
const MAX_EDITOR_SIZE_PT = 72;

/** Which line of which page is being edited. */
export type EditingLine = { page: number; lineId: number };

/** What "edit text" needs of the reader while it is on (B7-13, #750). */
export type EditableLinesSession = {
  /** The lines of a page, or why none can be edited. */
  getLines: (doc: DocumentId, pageIndex: number) => Promise<EditableLinesPage>;
  /** The installed fonts, to choose another than the one that stands in for the line's own. */
  getFonts?: () => Promise<FontInfo[]>;
  /** What a page came to (`null`: it could not be read), for the reader to say. */
  onPageStatus: (doc: DocumentId, pageIndex: number, result: EditableLinesPage | null) => void;
  /** Gets the words ready in the line's own font, or in `font` (`null`: the closest installed). */
  prepare: (pageIndex: number, line: EditableLine, text: string, font: FontId | null) => Promise<PreparedTextLine>;
  /** Puts the words in the line's place: one edit, undone in one step. */
  apply: (pageIndex: number, line: EditableLine, text: string, model: TextBoxModelId | null) => Promise<void>;
  /** A line that cannot be edited was activated: the reader says why. */
  onRefused: (line: EditableLine, reason: EditableLineRefusal) => void;
  editingLine: EditingLine | null;
  /** Opens the editor over a line (one at a time), or closes it (`null`). */
  onEditingLineChange: (target: EditingLine | null) => void;
  /**
   * The editor over `target` is done: it closes, unless another line's editor was opened
   * meanwhile (a click on another line commits this one first, and that takes a moment).
   */
  onEditingLineDone: (target: EditingLine) => void;
  onRegisterEditor?: (handle: InlineTextEditorHandle | null) => void;
};

export type PageEditableLinesProps = {
  session: EditableLinesSession;
  doc: DocumentId;
  index: number;
  /** Increments when in-memory OCR finishes for this page so lines reload automatically. */
  textVersion?: number;
  page: PageSize;
  rotation: Rotation;
  contractRotation: ContractRotation;
  box: PageBox;
  scale: number;
  left: number;
};

/** The lines of one page while "edit text" is on, as sibling buttons of the page's `<canvas>`. */
export function PageEditableLines({
  session,
  doc,
  index,
  textVersion = 0,
  page,
  rotation,
  contractRotation,
  box,
  scale,
  left,
}: PageEditableLinesProps) {
  const { getLines, editingLine, onEditingLineChange, onEditingLineDone } = session;
  const [loaded, setLoaded] = useState<{
    doc: DocumentId;
    index: number;
    textVersion: number;
    result: EditableLinesPage | null;
  } | null>(null);
  const statusRef = useRef(session.onPageStatus);
  const buttonRefs = useRef(new Map<number, HTMLButtonElement>());
  const pendingFocusRef = useRef<number | null>(null);

  useLayoutEffect(() => {
    statusRef.current = session.onPageStatus;
  });

  useEffect(() => {
    let current = true;
    getLines(doc, index).then(
      (result) => {
        if (!current) return;
        setLoaded({ doc, index, textVersion, result });
        statusRef.current(doc, index, result);
      },
      () => {
        if (!current) return;
        setLoaded({ doc, index, textVersion, result: null });
        statusRef.current(doc, index, null);
      },
    );
    return () => {
      current = false;
    };
  }, [getLines, doc, index, textVersion]);

  const result =
    loaded?.doc === doc && loaded.index === index && loaded.textVersion === textVersion ? loaded.result : undefined;
  const lines = result?.status === "usable" ? result.lines : null;
  const memoryOcr = result?.status === "usable" && result.memoryOcr;
  const editingId = editingLine?.page === index ? editingLine.lineId : null;

  // The line's button gets the focus back once its editor is gone (Esc, Enter or the buttons).
  useLayoutEffect(() => {
    if (editingId !== null || pendingFocusRef.current === null || !lines) return;
    const target = buttonRefs.current.get(pendingFocusRef.current);
    if (target) {
      pendingFocusRef.current = null;
      target.focus();
    }
  }, [editingId, lines]);

  if (!lines || lines.length === 0) return null;

  return (
    <div
      data-page-editable-lines={index + 1}
      className="pointer-events-none absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      {lines.map((line) => {
        const isEditing = editingId === line.id;
        const area = rectToBox(line.rect, page, rotation, box);
        const why = line.refusal === null ? null : t.refusals[line.refusal];
        const finish = (options?: { restoreFocus?: boolean }) => {
          if (options?.restoreFocus !== false) pendingFocusRef.current = line.id;
          onEditingLineDone({ page: index, lineId: line.id });
        };
        return (
          <Fragment key={line.id}>
            <button
              ref={(element) => {
                if (element) buttonRefs.current.set(line.id, element);
                else buttonRefs.current.delete(line.id);
              }}
              type="button"
              data-editable-line={line.id}
              data-refused={line.refusal ?? undefined}
              aria-label={why === null ? t.lineLabel(line.text) : t.refusedLabel(line.text, why)}
              aria-disabled={why === null ? undefined : true}
              aria-hidden={isEditing || undefined}
              tabIndex={isEditing ? -1 : 0}
              title={why ?? undefined}
              className={cn(
                "pointer-events-auto absolute rounded-[2px] border focus-visible:outline-2 focus-visible:outline-primary",
                why === null
                  ? "cursor-text border-sky-600/70 bg-sky-400/10 hover:bg-sky-400/25"
                  : "cursor-not-allowed border-dashed border-muted-foreground/60 bg-muted/20",
                isEditing && "invisible",
              )}
              style={{
                left: area.left,
                top: area.top,
                width: Math.max(area.width, 8),
                height: Math.max(area.height, 8),
              }}
              onClick={(event) => {
                event.stopPropagation();
                if (line.refusal !== null) session.onRefused(line, line.refusal);
                else onEditingLineChange({ page: index, lineId: line.id });
              }}
            />
            {isEditing && (
              <LineEditor
                key={`${doc}-${line.id}`}
                session={session}
                line={line}
                memoryOcr={memoryOcr}
                index={index}
                page={page}
                rotation={rotation}
                contractRotation={contractRotation}
                box={box}
                scale={scale}
                onFinish={finish}
              />
            )}
          </Fragment>
        );
      })}
    </div>
  );
}

type LineEditorProps = {
  session: EditableLinesSession;
  line: EditableLine;
  memoryOcr: boolean;
  index: number;
  page: PageSize;
  rotation: Rotation;
  contractRotation: ContractRotation;
  box: PageBox;
  scale: number;
  onFinish: (options?: { restoreFocus?: boolean }) => void;
};

/** The words got ready that the editor has something to say about before it puts them in. */
type Held = { text: string; font: FontId | null; prepared: PreparedTextLine; notes: string[] };

/** The editor over one line, and what it says before it puts the words in. */
function LineEditor({
  session,
  line,
  memoryOcr,
  index,
  page,
  rotation,
  contractRotation,
  box,
  scale,
  onFinish,
}: LineEditorProps) {
  const [held, setHeld] = useState<Held | null>(null);
  /** The installed font the user chose; `null` lets the app choose. */
  const [font, setFont] = useState<FontId | null>(null);
  /** Whether the editor offers the installed fonts: immediately on a scanned line, or once another font stood in for the line's own. */
  const [offerFonts, setOfferFonts] = useState(line.scanned);
  const [fonts, setFonts] = useState<FontInfo[] | null>(null);
  const getFonts = session.getFonts;
  const fontSelectId = useId();

  useEffect(() => {
    if (!offerFonts || fonts !== null || !getFonts) return;
    let current = true;
    getFonts().then(
      (list) => current && setFonts(list),
      () => current && setFonts([]),
    );
    return () => {
      current = false;
    };
  }, [offerFonts, fonts, getFonts]);

  const commit = async (typed: string): Promise<string | null | typeof KEEP_EDITING> => {
    const text = lineText(typed);
    // Only the spaces around or between the words changed: there is nothing to put in.
    if (text === line.text) return null;
    let prepared: PreparedTextLine;
    if (held !== null && held.text === text && held.font === font) {
      // Enter again: the user saw what the editor said.
      prepared = held.prepared;
    } else {
      try {
        prepared = await session.prepare(index, line, text, font);
      } catch (error) {
        setHeld(null);
        return lineProblem(error);
      }
      const notes = notesOn(line, prepared);
      if (notes.length > 0) {
        setHeld({ text, font, prepared, notes });
        if (prepared.substituted) setOfferFonts(true);
        return KEEP_EDITING;
      }
    }
    try {
      await session.apply(index, line, text, prepared.model);
    } catch (error) {
      setHeld(null);
      return lineProblem(error);
    }
    return null;
  };

  const extra =
    line.scanned || memoryOcr || held !== null || (offerFonts && fonts !== null && fonts.length > 0) ? (
      <div className="flex flex-col gap-1.5 text-xs">
        {line.scanned && (
          <p data-edit-text-scanned-hint="" className="text-muted-foreground">
            {t.scannedBackgroundHint}
          </p>
        )}
        {memoryOcr && (
          <p data-edit-text-memory-ocr-hint="" className="text-muted-foreground">
            {t.memoryOcrHint}
          </p>
        )}
        {held !== null && (
          <div aria-live="polite" data-edit-text-notes="" className="flex flex-col gap-0.5 text-foreground">
            {held.notes.map((note) => (
              <p key={note}>{note}</p>
            ))}
            <p className="text-muted-foreground">{t.again}</p>
          </div>
        )}
        {offerFonts && fonts !== null && fonts.length > 0 && (
          <div className="flex min-w-0 items-center gap-1.5">
            <label htmlFor={fontSelectId} className="shrink-0 text-muted-foreground">
              {t.font}
            </label>
            <select
              id={fontSelectId}
              value={font === null ? "" : String(font)}
              onChange={(event) => {
                const value = event.target.value;
                setFont(value === "" ? null : Number(value));
                setHeld(null);
              }}
              className="h-7 min-w-0 flex-1 rounded border bg-background px-1.5 text-xs text-foreground"
            >
              <option value="">{t.autoFont}</option>
              {fonts.map((info) => (
                <option key={info.id} value={info.id}>
                  {info.name}
                </option>
              ))}
            </select>
          </div>
        )}
      </div>
    ) : undefined;

  const size = Math.min(Math.max(line.size, MIN_EDITOR_SIZE_PT), MAX_EDITOR_SIZE_PT);
  return (
    <InlineTextEditor
      mode="edit"
      initialRect={line.rect}
      page={page}
      pageIndex={index}
      rotation={rotation}
      contractRotation={contractRotation}
      box={box}
      scale={scale}
      start={{
        text: line.text,
        font: "",
        style: { size, color: { r: 0, g: 0, b: 0 }, align: "left" },
        overflow: false,
        viewOnly: false,
        lineStep: 1200,
      }}
      plainText={{
        label: t.editorLabel,
        notice: t.notice,
        confirmLabel: t.save,
        cancelLabel: t.cancel,
        validate: validateLineText,
        escapeCancels: true,
        enterCommits: true,
        autoWidth: true,
        extra,
      }}
      onHandle={session.onRegisterEditor}
      onCommit={async (draft, options) => {
        const answer = await commit(draft.text);
        if (answer === null) onFinish(options);
        return answer;
      }}
      onCancel={onFinish}
    />
  );
}
