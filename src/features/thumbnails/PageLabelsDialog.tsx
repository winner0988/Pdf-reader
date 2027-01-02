// "頁碼標籤…" (#1007): the numbers the document itself gives its pages, such as i, ii for the front
// matter and 1, 2 for the rest. One range of pages at a time; the others keep theirs.

import { useId, useState, type FormEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { cleanPrefix, labelPrefix, labelProblem, LAST_LETTERS, pageLabel } from "@/features/thumbnails/pageLabels";
import { strings } from "@/i18n";
import { LIMITS, type PageLabelStyle } from "@/ipc/generated/contract";

const t = strings.pages.labels;

const STYLES: readonly PageLabelStyle[] = [
  "decimal",
  "lowerRoman",
  "upperRoman",
  "lowerAlpha",
  "upperAlpha",
  "none",
];

const FIELD = "h-8 rounded-md border bg-background px-2 aria-invalid:border-destructive";

/** `first` is 0-based. */
export type NewPageLabels = {
  first: number;
  count: number;
  style: PageLabelStyle;
  prefix: string;
  start: number;
};

type PageLabelsDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  pageCount: number;
  /** 0-based and in order: the range starts out as the first to the last of them. */
  selectedPages: readonly number[];
  /** The document has labels of its own, readable or not, which can be removed. */
  hasLabels: boolean;
  onLabel: (labels: NewPageLabels) => void;
  onRemove: () => void;
};

/** The number typed in a field; NaN for none, or for anything but digits. */
function typed(text: string): number {
  return /^\d+$/.test(text.trim()) ? Number(text) : Number.NaN;
}

export function PageLabelsDialog({
  open,
  onOpenChange,
  pageCount,
  selectedPages,
  hasLabels,
  onLabel,
  onRemove,
}: PageLabelsDialogProps) {
  const [first, setFirst] = useState("1");
  const [last, setLast] = useState("1");
  const [style, setStyle] = useState<PageLabelStyle>("decimal");
  const [prefixText, setPrefixText] = useState("");
  const [start, setStart] = useState("1");
  const id = useId();

  // Every time it opens, it starts over.
  const [wasOpen, setWasOpen] = useState(false);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setFirst(String((selectedPages[0] ?? 0) + 1));
      setLast(String((selectedPages.at(-1) ?? pageCount - 1) + 1));
      setStyle("decimal");
      setPrefixText("");
      setStart("1");
    }
  }

  const numbered = style !== "none";
  const prefix = labelPrefix(style, prefixText);
  const form = { first: typed(first), last: typed(last), style, prefix, start: numbered ? typed(start) : 1 };
  const problem = open ? labelProblem(form, pageCount) : null;
  const count = form.last - form.first + 1;
  const problemId = `${id}-problem`;
  /** Marks the field that `wrong` is about. */
  const invalid = (wrong: boolean) => (wrong ? { "aria-invalid": true, "aria-describedby": problemId } : {});

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    onOpenChange(false);
    onLabel({ first: form.first - 1, count, style, prefix, start: form.start });
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        {/* Its own check, with its own message: the browser's would stop the form silently. */}
        <form noValidate onSubmit={submit} className="grid gap-4">
          <DialogHeader>
            <DialogTitle>{t.title}</DialogTitle>
            <DialogDescription>{t.description}</DialogDescription>
          </DialogHeader>
          <div className="grid gap-3 text-sm">
            <fieldset>
              <legend className="mb-1 font-medium">{t.pages(pageCount)}</legend>
              <div className="flex items-center gap-2">
                <input
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={pageCount}
                  value={first}
                  aria-label={t.first}
                  {...invalid(problem === "range")}
                  onChange={(event) => setFirst(event.target.value)}
                  className={`${FIELD} w-24`}
                />
                <span aria-hidden>{t.to}</span>
                <input
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={pageCount}
                  value={last}
                  aria-label={t.last}
                  {...invalid(problem === "range")}
                  onChange={(event) => setLast(event.target.value)}
                  className={`${FIELD} w-24`}
                />
              </div>
            </fieldset>
            <div className="grid gap-1">
              <label htmlFor={`${id}-style`} className="font-medium">
                {t.style}
              </label>
              <select
                id={`${id}-style`}
                value={style}
                {...invalid(problem === "pastLetters")}
                onChange={(event) => setStyle(event.target.value as PageLabelStyle)}
                className={`${FIELD} w-full`}
              >
                {STYLES.map((each) => (
                  <option key={each} value={each}>
                    {t.styles[each]}
                  </option>
                ))}
              </select>
            </div>
            <div className="flex gap-3">
              <div className="grid flex-1 gap-1">
                <label htmlFor={`${id}-prefix`} className="font-medium">
                  {t.prefix}
                </label>
                <input
                  id={`${id}-prefix`}
                  value={prefixText}
                  spellCheck={false}
                  {...invalid(problem === "noPrefix" || problem === "tooLong")}
                  onChange={(event) => setPrefixText(cleanPrefix(event.target.value))}
                  className={`${FIELD} w-full`}
                />
              </div>
              <div className="grid gap-1">
                <label htmlFor={`${id}-start`} className="font-medium">
                  {t.start}
                </label>
                <input
                  id={`${id}-start`}
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={LIMITS.maxPageLabelStart}
                  value={start}
                  disabled={!numbered}
                  {...invalid(problem === "start")}
                  onChange={(event) => setStart(event.target.value)}
                  className={`${FIELD} w-28 disabled:opacity-50`}
                />
              </div>
            </div>
            {problem ? (
              <p id={problemId} role="alert" className="text-destructive">
                {problem === "range"
                  ? t.badRange(pageCount)
                  : problem === "start"
                    ? t.badStart(LIMITS.maxPageLabelStart)
                    : problem === "pastLetters"
                      ? t.pastLetters(LAST_LETTERS)
                      : t[problem]}
              </p>
            ) : (
              <p role="status" className="break-all text-muted-foreground">
                {t.preview(
                  form.first,
                  pageLabel(style, prefix, form.start),
                  form.last,
                  pageLabel(style, prefix, form.start + count - 1),
                )}
              </p>
            )}
          </div>
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              className="sm:mr-auto"
              disabled={!hasLabels}
              onClick={() => {
                onOpenChange(false);
                onRemove();
              }}
            >
              {t.remove}
            </Button>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              {t.cancel}
            </Button>
            <Button type="submit" disabled={problem !== null}>
              {t.confirm}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
