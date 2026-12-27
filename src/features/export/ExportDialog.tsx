import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { pageOf, type OutlineView } from "@/features/outline/tree";
import type { ExportApi, ExportJob } from "@/features/export/api";
import { formatPageList, pagesInRange, type PrintRange } from "@/features/print/range";
import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import { LIMITS, type DocumentId, type ErrorCode, type ExportFormat, type OcrProgress } from "@/ipc/generated/contract";

type ExportDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  doc: DocumentId;
  pageCount: number;
  currentPage: number;
  /** The document is encrypted: it cannot be saved as PDF files (B2-06). */
  encrypted?: boolean;
  /** Pages (0-based) to save as a PDF file, chosen in the thumbnails: the dialog opens with them. */
  preset?: number[] | null;
  /** The document's bookmarks, as far as they are read: it can be split by them (B11-01). */
  outline?: OutlineView;
  api: ExportApi;
  /** The export ended: what to tell the user (how many pages were written). */
  onFinished: (message: string) => void;
  /**
   * What recognising the document's scanned pages (OCR) has found so far: a Markdown export
   * recognises scans by default unless it is known that the document has none (ADR 0040, #855).
   */
  ocrProgress?: OcrProgress | null;
};

/** Whether the pages were all looked at for scans and none was found. */
function knownToHaveNoScans(progress: OcrProgress | null | undefined): boolean {
  return progress != null && progress.pages > 0 && progress.checked >= progress.pages && progress.scans === 0;
}

type Problem =
  | "invalid"
  | "tooMany"
  | "perFile"
  | "tooManyFiles"
  | "maxSize"
  | "tooManyParts"
  | "noBookmarks"
  | "tooManyChapters"
  /** The export failed: with what, and whether files saved before that stay in the folder. */
  | { code: ErrorCode; kept: boolean };

/** The errors whose usual message says why an export failed. */
const EXPLAINED: ReadonlySet<ErrorCode> = new Set<ErrorCode>([
  "readOnly",
  "diskFull",
  "fileInUse",
  "unwritable",
  "notAllowed",
  "workerCrashed",
  "workerTimeout",
]);

/** A megabyte as Windows counts file sizes. */
const MB = 1024 * 1024;
/** The smallest size offered, rounded up to what one decimal can say. */
const MIN_SIZE_MB = (Math.ceil((LIMITS.minSplitFileBytes / MB) * 10) / 10).toFixed(1);

/** Why the document cannot be split by its bookmarks, or null if it can (B11-01). */
function noSplitByBookmark(outline: OutlineView): string | null {
  const t = strings.export;
  if (outline.status === "loading") return t.bookmarksLoading;
  if (outline.status === "failed") return t.bookmarksFailed;
  if (outline.status !== "ready") return t.noBookmarks;
  if (outline.truncated) return t.tooManyBookmarks;
  return outline.items.some((item) => item.depth === 0 && pageOf(item) !== null) ? null : t.noBookmarks;
}

/** The bytes of a size in MB as it was typed, or null if it is no size a file can have. */
function sizeInBytes(text: string): number | null {
  const typed = text.trim();
  if (!/^\d+(\.\d+)?$/.test(typed)) return null;
  const bytes = Math.floor(Number(typed) * MB);
  return bytes >= LIMITS.minSplitFileBytes && bytes <= LIMITS.maxSplitFileBytes ? bytes : null;
}

const RESOLUTIONS = [72, 150, 300];

/**
 * Chooses what to export (B2-04, #111, B2-06, B3-02): the text, a Word document, page images (PNG
 * or JPG) or PDF files (the pages as one file, so many pages to a file, or the whole document by
 * its bookmarks or by size, B11-01), and which pages. The main process then
 * asks where, in the system's dialog, and writes the files; this dialog shows the progress.
 */
export function ExportDialog({
  open,
  onOpenChange,
  doc,
  pageCount,
  currentPage,
  encrypted = false,
  preset = null,
  outline = { status: "none" },
  api,
  onFinished,
  ocrProgress = null,
}: ExportDialogProps) {
  const t = strings.export;
  const [kind, setKind] = useState<ExportFormat["kind"]>("text");
  const [keepLayout, setKeepLayout] = useState(true);
  const keepLayoutNoteId = useId();
  const textOnlyNoteId = useId();
  const [recognise, setRecognise] = useState(() => !knownToHaveNoScans(ocrProgress));
  const recogniseId = useId();
  const [dpi, setDpi] = useState(150);
  const [perFile, setPerFile] = useState("10");
  const perFileLabelId = useId();
  const [maxSize, setMaxSize] = useState("10");
  const maxSizeLabelId = useId();
  const bookmarkNoteId = useId();
  const sizeNoteId = useId();
  const noBookmarks = noSplitByBookmark(outline);
  const [range, setRange] = useState<PrintRange["kind"]>("all");
  const [text, setText] = useState("");
  const [problem, setProblem] = useState<Problem | null>(null);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  /** From "匯出…" until the export ends (the system's dialog comes first). */
  const [active, setActive] = useState(false);
  const running = useRef<ExportJob | null>(null);
  const written = useRef(0);
  /** These take the whole document, whatever pages are chosen (B11-01). */
  const whole = kind === "pdfByBookmark" || kind === "pdfBySize";
  const pdf = kind === "pdf" || kind === "pdfEvery" || whole;
  const formatId = useId();
  const rangeId = useId();
  const pagesId = useId();
  const problemId = useId();

  // Every time it opens, it starts over.
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setRange(preset ? "pages" : "all");
      setText(preset ? formatPageList(preset) : "");
      if (preset) setKind("pdf");
      // What was chosen last time may not be possible for this document.
      else if ((pdf && encrypted) || (kind === "pdfByBookmark" && noBookmarks !== null)) setKind("text");
      setProblem(null);
      setProgress(null);
      setKeepLayout(true);
      setRecognise(!knownToHaveNoScans(ocrProgress));
    }
  }
  useEffect(
    () => () => {
      if (running.current) void api.cancel(running.current.request);
    },
    [api],
  );

  const choose = (next: ExportFormat["kind"]) => {
    // What was wrong with the choice before is not wrong with this one.
    if (next !== kind) setProblem(null);
    setKind(next);
  };

  const close = () => {
    if (running.current) void api.cancel(running.current.request);
    onOpenChange(false);
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (active) return;
    const chosen: PrintRange = whole
      ? { kind: "all" }
      : range === "pages"
        ? { kind: "pages", text }
        : { kind: range };
    // A PDF file takes its pages by reference: as many as a document has.
    const result = pagesInRange(chosen, pageCount, currentPage, pdf ? LIMITS.maxPageCount : LIMITS.maxExportPages);
    if ("error" in result) {
      setProblem(result.error);
      return;
    }
    let format: ExportFormat;
    if (kind === "pdfEvery") {
      const count = /^\d+$/.test(perFile.trim()) ? Number(perFile.trim()) : 0;
      if (count < 1) {
        setProblem("perFile");
        return;
      }
      if (Math.ceil(result.pages.length / count) > LIMITS.maxSplitFiles) {
        setProblem("tooManyFiles");
        return;
      }
      // More pages than a document has make one file, and a larger number could not be sent.
      format = { kind: "pdfEvery", count: Math.min(count, LIMITS.maxPageCount) };
    } else if (kind === "pdfBySize") {
      const maxBytes = sizeInBytes(maxSize);
      if (maxBytes === null) {
        setProblem("maxSize");
        return;
      }
      format = { kind, maxBytes };
    } else if (kind === "pdfByBookmark") {
      // The bookmarks may have changed since they were chosen.
      if (noBookmarks !== null) {
        setProblem("noBookmarks");
        return;
      }
      format = { kind };
    } else if (kind === "png" || kind === "jpg") {
      format = { kind, dpi };
    } else if (kind === "docx") {
      format = { kind, keepLayout };
    } else if (kind === "markdown") {
      format = { kind, recognise };
    } else {
      format = { kind };
    }
    setProblem(null);
    written.current = 0;
    const files = format.kind === "pdfEvery" ? Math.ceil(result.pages.length / format.count) : 1;
    const job = api.exportPages(doc, whole ? [] : result.pages, format, (done, total) => {
      written.current = done;
      setProgress({ done, total });
    });
    running.current = job;
    setActive(true);
    job.done.then(
      (exported) => {
        running.current = null;
        setActive(false);
        setProgress(null);
        // Null: the user closed the system's dialog; this one stays for another try.
        if (exported) {
          onOpenChange(false);
          const pages = result.pages.length;
          const scans = exported.scansNotRecognised;
          onFinished(
            format.kind === "pdfEvery"
              ? t.splitDone(files, pages)
              : exported.splitFilesOverSize > 0
                ? t.splitDoneOverSize(exported.splitFiles, pages, exported.splitFilesOverSize)
                : exported.splitFiles > 0
                  ? t.splitDone(exported.splitFiles, pages)
              : scans > 0
                ? t.doneWithScans(pages, scans)
                : t.done(pages),
          );
        }
      },
      (error: unknown) => {
        running.current = null;
        setActive(false);
        setProgress(null);
        const code = errorCodeOf(error);
        // One file, written whole or not at all.
        const oneFile = kind === "text" || kind === "docx" || kind === "markdown";
        if (code === "cancelled") {
          onOpenChange(false);
          onFinished(t.stopped(oneFile ? 0 : written.current));
        } else {
          setProblem(
            code !== "tooManyFiles"
              ? { code, kept: !oneFile && kind !== "pdf" && written.current > 0 }
              : kind === "pdfByBookmark"
                ? "tooManyChapters"
                : "tooManyParts",
          );
        }
      },
    );
  };

  /** Below the choice to split by bookmarks: why it cannot be made, or what the files are. */
  const bookmarkNote = encrypted ? null : (noBookmarks ?? (kind === "pdfByBookmark" ? t.pdfByBookmarkNote : null));
  const message =
    problem === "invalid"
      ? strings.print.invalid(pageCount)
      : problem === "tooMany"
        ? t.tooMany(pdf ? LIMITS.maxPageCount : LIMITS.maxExportPages)
        : problem === "perFile"
          ? t.perFileInvalid
          : problem === "tooManyFiles"
            ? t.tooManyFiles(LIMITS.maxSplitFiles)
            : problem === "maxSize"
              ? t.maxSizeInvalid(MIN_SIZE_MB, LIMITS.maxSplitFileBytes / MB)
              : problem === "tooManyParts"
                ? t.tooManyParts(LIMITS.maxSplitFiles)
                : problem === "tooManyChapters"
                  ? t.tooManyChapters(LIMITS.maxSplitFiles)
                  : problem === "noBookmarks"
                    ? noBookmarks
                    : problem !== null
                      ? t.failedBecause(
                          EXPLAINED.has(problem.code) ? strings.error.messages[problem.code] : null,
                          problem.kept,
                        )
                      : null;

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? onOpenChange(true) : close())}>
      <DialogContent className="flex max-h-[90vh] flex-col">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.note}</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="flex min-h-0 flex-col gap-4">
          {/* Only the choices scroll in a low window: what went wrong and the buttons stay in sight. */}
          <div
            data-export-choices
            // Nothing in it can have the focus while an export runs, and it may still have to be scrolled.
            tabIndex={active ? 0 : undefined}
            className="-mx-1 min-h-0 space-y-4 overflow-y-auto px-1">
            <fieldset disabled={active} className="space-y-2 text-sm">
              <legend id={formatId} className="font-medium">
                {t.format}
              </legend>
              <label className="flex items-center gap-2">
                <input type="radio" name="format" checked={kind === "text"} onChange={() => choose("text")} />
                {t.text}
              </label>
              <label className="flex items-center gap-2">
                <input type="radio" name="format" checked={kind === "docx"} onChange={() => choose("docx")} />
                {t.docx}
              </label>
              {kind === "docx" && (
                <div className="space-y-1.5 pl-6" role="radiogroup" aria-label={t.docxLayoutLabel}>
                  <p className="text-xs text-muted-foreground">{t.docxNote}</p>
                  <label className="flex items-center gap-2">
                    <input
                      type="radio"
                      name="docxLayout"
                      aria-describedby={keepLayoutNoteId}
                      checked={keepLayout}
                      onChange={() => setKeepLayout(true)}
                    />
                    {t.docxKeepLayout}
                  </label>
                  <p id={keepLayoutNoteId} className="pl-6 text-xs text-muted-foreground">
                    {t.docxKeepLayoutNote}
                  </p>
                  <label className="flex items-center gap-2">
                    <input
                      type="radio"
                      name="docxLayout"
                      aria-describedby={textOnlyNoteId}
                      checked={!keepLayout}
                      onChange={() => setKeepLayout(false)}
                    />
                    {t.docxTextOnly}
                  </label>
                  <p id={textOnlyNoteId} className="pl-6 text-xs text-muted-foreground">
                    {t.docxTextOnlyNote}
                  </p>
                </div>
              )}
              <label className="flex items-center gap-2">
                <input type="radio" name="format" checked={kind === "markdown"} onChange={() => choose("markdown")} />
                {t.markdown}
              </label>
              {kind === "markdown" && (
                <>
                  <p className="pl-6 text-xs text-muted-foreground">{t.markdownNote}</p>
                  <label className="flex items-center gap-2 pl-6">
                    <input
                      type="checkbox"
                      aria-describedby={recogniseId}
                      checked={recognise}
                      onChange={(event) => setRecognise(event.target.checked)}
                    />
                    {t.recogniseScans}
                  </label>
                  <p id={recogniseId} className="pl-12 text-xs text-muted-foreground">
                    {t.recogniseScansNote}
                  </p>
                </>
              )}
              <label className="flex items-center gap-2">
                <input type="radio" name="format" checked={kind === "png"} onChange={() => choose("png")} />
                {t.png}
              </label>
              <label className="flex items-center gap-2">
                <input type="radio" name="format" checked={kind === "jpg"} onChange={() => choose("jpg")} />
                {t.jpg}
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="radio"
                  name="format"
                  disabled={encrypted}
                  checked={kind === "pdf"}
                  onChange={() => choose("pdf")}
                />
                {t.pdf}
              </label>
              <div className="flex items-center gap-2">
                <input
                  type="radio"
                  name="format"
                  aria-labelledby={perFileLabelId}
                  disabled={encrypted}
                  checked={kind === "pdfEvery"}
                  onChange={() => choose("pdfEvery")}
                />
                <span id={perFileLabelId}>{t.pdfEvery}</span>
                <input
                  type="text"
                  inputMode="numeric"
                  aria-label={t.perFile}
                  aria-invalid={problem === "perFile" || problem === "tooManyFiles"}
                  aria-describedby={message ? problemId : undefined}
                  disabled={encrypted}
                  className="h-8 w-16 rounded-md border border-input bg-background px-2 outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 disabled:opacity-50"
                  value={perFile}
                  // Not on focus: the focus comes here by itself when the dialog opens, and with Tab.
                  onClick={() => choose("pdfEvery")}
                  onChange={(event) => {
                    choose("pdfEvery");
                    setPerFile(event.target.value);
                    setProblem(null);
                  }}
                />
              </div>
              <label className="flex items-center gap-2">
                <input
                  type="radio"
                  name="format"
                  aria-describedby={bookmarkNote ? bookmarkNoteId : undefined}
                  disabled={encrypted || noBookmarks !== null}
                  checked={kind === "pdfByBookmark"}
                  onChange={() => choose("pdfByBookmark")}
                />
                {t.pdfByBookmark}
              </label>
              {bookmarkNote && (
                <p id={bookmarkNoteId} className="pl-6 text-xs text-muted-foreground">
                  {bookmarkNote}
                </p>
              )}
              <div className="flex items-center gap-2">
                <input
                  type="radio"
                  name="format"
                  aria-labelledby={maxSizeLabelId}
                  aria-describedby={kind === "pdfBySize" ? sizeNoteId : undefined}
                  disabled={encrypted}
                  checked={kind === "pdfBySize"}
                  onChange={() => choose("pdfBySize")}
                />
                <span id={maxSizeLabelId}>{t.pdfBySize}</span>
                <input
                  type="text"
                  inputMode="decimal"
                  aria-label={t.maxSize}
                  aria-invalid={problem === "maxSize" || problem === "tooManyParts"}
                  aria-describedby={message ? problemId : undefined}
                  disabled={encrypted}
                  className="h-8 w-16 rounded-md border border-input bg-background px-2 outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 disabled:opacity-50"
                  value={maxSize}
                  onClick={() => choose("pdfBySize")}
                  onChange={(event) => {
                    choose("pdfBySize");
                    setMaxSize(event.target.value);
                    setProblem(null);
                  }}
                />
                <span aria-hidden="true">MB</span>
              </div>
              {kind === "pdfBySize" && (
                <p id={sizeNoteId} className="pl-6 text-xs text-muted-foreground">
                  {t.pdfBySizeNote}
                </p>
              )}
              {encrypted && <p className="pl-6 text-xs text-muted-foreground">{t.encryptedNote}</p>}
              {/* The images' resolution, PNG or JPG alike. */}
              <div className="flex items-center gap-2 pl-6">
                <select
                  aria-label={t.resolution}
                  className="h-8 rounded-md border border-input bg-background px-2 disabled:opacity-50"
                  disabled={kind !== "png" && kind !== "jpg"}
                  value={dpi}
                  onChange={(event) => setDpi(Number(event.target.value))}
                >
                  {RESOLUTIONS.map((value) => (
                    <option key={value} value={value}>
                      {t.dpi(value)}
                    </option>
                  ))}
                </select>
              </div>
            </fieldset>
            <fieldset disabled={active || whole} className="space-y-2 text-sm">
              <legend id={rangeId} className="font-medium">
                {t.range}
              </legend>
              <label className="flex items-center gap-2">
                <input type="radio" name="range" checked={whole || range === "all"} onChange={() => setRange("all")} />
                {strings.print.all(pageCount)}
              </label>
              <label className="flex items-center gap-2">
                <input type="radio" name="range" checked={!whole && range === "current"} onChange={() => setRange("current")} />
                {strings.print.current(currentPage)}
              </label>
              <div className="flex items-center gap-2">
                <input
                  type="radio"
                  name="range"
                  aria-labelledby={pagesId}
                  checked={!whole && range === "pages"}
                  onChange={() => setRange("pages")}
                />
                <span id={pagesId}>{strings.print.pages}</span>
                <input
                  type="text"
                  aria-labelledby={pagesId}
                  aria-invalid={problem === "invalid"}
                  aria-describedby={message ? problemId : undefined}
                  placeholder={strings.print.pagesPlaceholder}
                  className="h-8 w-44 rounded-md border border-input bg-background px-2 outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20"
                  value={text}
                  onClick={() => setRange("pages")}
                  onChange={(event) => {
                    setRange("pages");
                    setText(event.target.value);
                    setProblem(null);
                  }}
                />
              </div>
              {whole && <p className="text-xs text-muted-foreground">{t.wholeDocument}</p>}
            </fieldset>
          </div>
          {message && (
            <p id={problemId} role="alert" className="text-sm text-destructive">
              {message}
            </p>
          )}
          {progress && (
            <p role="status" className="text-sm text-muted-foreground">
              {t.progress(progress.done, progress.total)}
            </p>
          )}
          <DialogFooter>
            {active ? (
              <Button type="button" variant="outline" onClick={close}>
                {t.stop}
              </Button>
            ) : (
              <>
                <Button type="button" variant="outline" onClick={close}>
                  {t.cancel}
                </Button>
                <Button type="submit">{t.start}</Button>
              </>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
