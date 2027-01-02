import { Loader2, LockKeyhole, TriangleAlert } from "lucide-react";
import { useEffect, useId, useState } from "react";

import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import type { RecentApi } from "@/features/recent/api";
import { RecentFiles } from "@/features/recent/RecentFiles";
import { RETRYABLE_ERRORS, type ErrorCode } from "@/features/shell/model";
import { StartIllustration } from "@/features/shell/StartIllustration";
import { strings } from "@/i18n";

/** The start screen: open a file, or one of the recently opened ones (#73). */
export function EmptyState({
  onOpen,
  onCreate,
  onCreateBlank,
  onCreateFromClipboard,
  onScan,
  onMerge,
  onSearchAll,
  recent,
}: {
  onOpen: () => void;
  /** Makes a PDF of files (B3-03); without it (demo data, tests) it is not offered. */
  onCreate?: () => void;
  /** Makes a PDF of blank pages, or of what was copied (B10-02, #932); offered as the one above is. */
  onCreateBlank?: () => void;
  onCreateFromClipboard?: () => void;
  /** Creates a PDF from a WIA scanner (B7-07, #689); without it (demo data, tests) it is not offered. */
  onScan?: () => void;
  /** Combines multiple PDFs into a new file (B5-03, #440); without it, not offered. */
  onMerge?: () => void;
  /** Searches every document opened before (B3-21); offered only while the text index is on. */
  onSearchAll?: () => void;
  recent?: RecentApi;
}) {
  const t = strings.empty;
  return (
    <div className="flex h-full flex-col items-center justify-center gap-4 p-8 text-center">
      <StartIllustration className="size-24 text-muted-foreground" aria-hidden="true" />
      <h1 className="text-2xl font-semibold">{t.title}</h1>
      <Button size="lg" autoFocus onClick={onOpen}>
        {t.openButton}
      </Button>
      <p className="text-sm text-muted-foreground">{t.dropHint}</p>
      {(onCreate || onCreateBlank || onCreateFromClipboard || onScan || onMerge || onSearchAll) && (
        <div className="flex flex-wrap justify-center gap-2">
          {onCreate && (
            <Button variant="outline" onClick={onCreate}>
              {t.createButton}
            </Button>
          )}
          {onCreateBlank && (
            <Button variant="outline" onClick={onCreateBlank}>
              {t.createBlankButton}
            </Button>
          )}
          {onCreateFromClipboard && (
            <Button variant="outline" onClick={onCreateFromClipboard}>
              {t.createFromClipboardButton}
            </Button>
          )}
          {onScan && (
            <Button variant="outline" onClick={onScan}>
              {t.scanButton}
            </Button>
          )}
          {onMerge && (
            <Button variant="outline" onClick={onMerge}>
              {t.mergeButton}
            </Button>
          )}
          {onSearchAll && (
            <Button variant="outline" onClick={onSearchAll}>
              {t.searchAllButton}
            </Button>
          )}
        </div>
      )}
      {recent && <RecentFiles api={recent} />}
      <p className="mt-6 rounded-md bg-muted px-4 py-2 text-xs text-muted-foreground">{t.privacyNote}</p>
    </div>
  );
}

/** Appears only after `delayMs`, so fast opens do not flash (docs/ux/screen-map.md, section 2). */
export function LoadingState({ displayName, delayMs = 300 }: { displayName: string; delayMs?: number }) {
  const [visible, setVisible] = useState(delayMs <= 0);
  useEffect(() => {
    if (delayMs <= 0) return;
    const timer = window.setTimeout(() => setVisible(true), delayMs);
    return () => window.clearTimeout(timer);
  }, [delayMs]);

  if (!visible) return null;
  return (
    <div role="status" className="flex h-full items-center justify-center p-8 animate-in fade-in-0 duration-200 ease-out motion-reduce:animate-none">
      <div className="relative flex flex-col items-center">
        {/* Page loading skeleton */}
        <div
          aria-hidden="true"
          className="flex h-[360px] w-[260px] flex-col gap-3 rounded-sm border bg-card p-6 shadow-sm ring-1 ring-border sm:h-[420px] sm:w-[300px]"
        >
          <Skeleton className="h-4 w-3/4" />
          <Skeleton className="mt-2 h-2.5 w-full" />
          <Skeleton className="h-2.5 w-5/6" />
          <Skeleton className="h-2.5 w-4/5" />
          <Skeleton className="mt-4 h-24 w-full sm:h-28" />
          <Skeleton className="mt-3 h-2.5 w-full" />
          <Skeleton className="h-2.5 w-11/12" />
          <Skeleton className="h-2.5 w-2/3" />
        </div>
        {/* Centered status badge floating above page skeleton */}
        <div className="absolute inset-0 flex items-center justify-center p-4">
          <div className="flex max-w-xs items-center gap-3 rounded-lg border bg-background/95 px-5 py-4 shadow-md backdrop-blur-xs">
            <Loader2 className="size-5 shrink-0 animate-spin text-primary motion-reduce:animate-none" aria-hidden="true" />
            <span className="truncate">{strings.loading(displayName)}</span>
          </div>
        </div>
      </div>
    </div>
  );
}

type PasswordStateProps = {
  displayName: string;
  /** The last password did not open the document. */
  wrong: boolean;
  /**
   * The user may ask for the password to be remembered (B2-26, ADR 0017): the file says where it
   * is looked up. `false` says that it cannot be, `undefined` says nothing.
   */
  canRemember?: boolean;
  /** The password the app remembered did not open the file. */
  rememberedFailed?: boolean;
  /** Whether "remember" is ticked. The shell keeps it across a wrong password; without it the box has its own. */
  remember?: boolean;
  onRememberChange?: (remember: boolean) => void;
  onUnlock: (password: string, remember: boolean) => void;
  onCancel: () => void;
};

/**
 * An encrypted document asks for its password (MVP-16, docs/architecture/encryption.md). The
 * field is cleared as soon as the password is handed to the main process, which gives it to the
 * document's own worker and keeps nothing, and as soon as the user cancels.
 */
export function PasswordState({
  displayName,
  wrong,
  canRemember,
  rememberedFailed = false,
  remember,
  onRememberChange,
  onUnlock,
  onCancel,
}: PasswordStateProps) {
  const t = strings.password;
  const [password, setPassword] = useState("");
  const [ownRemember, setOwnRemember] = useState(false);
  // Off unless the user ticks it: the app keeps a password only when asked.
  const remembering = canRemember === true && (remember ?? ownRemember);
  const rememberId = useId();
  const titleId = useId();
  const fieldId = useId();
  const errorId = useId();
  return (
    <form
      aria-labelledby={titleId}
      className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center"
      onSubmit={(event) => {
        event.preventDefault();
        if (password === "") return;
        onUnlock(password, remembering);
        setPassword("");
      }}
    >
      <LockKeyhole className="size-12 text-muted-foreground" aria-hidden />
      <h1 id={titleId} className="text-xl font-semibold">
        {t.title}
      </h1>
      <p className="max-w-md text-muted-foreground">{t.description(displayName)}</p>
      {rememberedFailed && !wrong && (
        <p role="status" className="max-w-md text-sm text-muted-foreground">
          {t.rememberedFailed}
        </p>
      )}
      <label htmlFor={fieldId} className="sr-only">
        {t.label}
      </label>
      <input
        id={fieldId}
        type="password"
        autoFocus
        autoComplete="off"
        spellCheck={false}
        aria-invalid={wrong}
        aria-describedby={wrong ? errorId : undefined}
        placeholder={t.label}
        // Like the other fields' focus ring, but red while the last password was wrong: the
        // invalid state stays visible while the field has focus.
        className="h-9 w-72 rounded-md border border-input bg-background px-3 outline-none transition-[color,box-shadow] focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20"
        value={password}
        onChange={(event) => setPassword(event.target.value)}
      />
      {wrong && (
        <p id={errorId} role="alert" className="text-sm text-destructive">
          {t.wrong}
        </p>
      )}
      {canRemember === true && (
        <label htmlFor={rememberId} className="flex max-w-md items-start gap-2 text-left text-sm">
          <input
            id={rememberId}
            type="checkbox"
            className="mt-1"
            checked={remembering}
            onChange={(event) => (onRememberChange ?? setOwnRemember)(event.target.checked)}
          />
          <span>
            {t.remember}
            <span className="block text-xs text-muted-foreground">{t.rememberNote}</span>
          </span>
        </label>
      )}
      {canRemember === false && <p className="max-w-md text-xs text-muted-foreground">{t.cannotRemember}</p>}
      <div className="mt-2 flex gap-2">
        <Button type="submit" disabled={password === ""}>
          {t.submit}
        </Button>
        <Button
          type="button"
          variant="outline"
          onClick={() => {
            // The tab may take a moment to close.
            setPassword("");
            onCancel();
          }}
        >
          {t.cancel}
        </Button>
      </div>
    </form>
  );
}

type ErrorStateProps = {
  code: ErrorCode;
  displayName?: string;
  onOpen: () => void;
  onRetry?: () => void;
};

export function ErrorState({ code, displayName, onOpen, onRetry }: ErrorStateProps) {
  const t = strings.error;
  const canRetry = RETRYABLE_ERRORS.has(code) && onRetry !== undefined;
  return (
    <div role="alert" className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
      <TriangleAlert className="size-12 text-destructive" aria-hidden />
      <h1 className="text-xl font-semibold">{t.title}</h1>
      <p className="text-muted-foreground">{t.messages[code]}</p>
      {displayName && <p className="text-sm text-muted-foreground">{displayName}</p>}
      <div className="mt-2 flex gap-2">
        <Button onClick={onOpen}>{t.openAnother}</Button>
        {canRetry && (
          <Button variant="outline" onClick={onRetry}>
            {t.retry}
          </Button>
        )}
      </div>
    </div>
  );
}
