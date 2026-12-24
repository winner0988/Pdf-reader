import { useId, useState } from "react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { authorNameProblem } from "@/features/annotations/model";
import type { OcrApi } from "@/features/ocr/api";
import { OcrSection } from "@/features/ocr/OcrSection";
import type { RecentApi } from "@/features/recent/api";
import { SensitiveSection, type SensitiveListApi } from "@/features/sensitive/SensitiveSection";
import type { SignaturesApi } from "@/features/annotations/signaturesApi";
import type { CertificateMemoryApi } from "@/features/signing/api";
import { SignaturesSection } from "@/features/settings/SignaturesSection";
import { FontsSection, type FontsApi } from "@/features/settings/FontsSection";
import { PasswordsSection, type PasswordsApi } from "@/features/settings/PasswordsSection";
import type { UpdatesApi } from "@/features/settings/updates";
import { UpdatesSection } from "@/features/settings/UpdatesSection";
import { useSettings } from "@/features/settings/useSettings";
import { TextIndexSection } from "@/features/textIndex/TextIndexSection";
import { useTextIndex } from "@/features/textIndex/useTextIndex";
import { useTheme, type ThemePreference } from "@/features/theme/useTheme";
import { getSystemLanguage, strings } from "@/i18n";
import { LIMITS, type LanguagePreference } from "@/ipc/generated/contract";

type SettingsDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The recent files list (#73); without it (demo data, tests) its settings are not shown. */
  recentApi?: RecentApi;
  /** The update check (#64); without it (demo data, tests) it is not shown. */
  updatesApi?: UpdatesApi;
  /** Recognising the text of scanned pages (B2-10); without it (demo data, tests) it is not shown. */
  ocrApi?: OcrApi;
  /** Custom imported fonts for text boxes (B2-32); without it (demo data, tests) they are not shown. */
  fontsApi?: FontsApi;
  /** The passwords the app remembers (B2-26); without it (demo data, tests) they are not shown. */
  passwordsApi?: PasswordsApi;
  /** The files marked as sensitive here (B3-05); without it (demo data, tests) they are not shown. */
  sensitiveApi?: SensitiveListApi;
  /** Reusable signatures (B6-02); without it (demo data, tests) they are not shown. */
  signaturesApi?: SignaturesApi;
  /** Remembering the last store signing certificate (B9-04); without it, not shown. */
  signingApi?: CertificateMemoryApi;
};

const THEMES: ThemePreference[] = ["system", "light", "dark"];
const LANGUAGES: LanguagePreference[] = ["zh-TW", "en", "system"];

/**
 * The settings (B2-12): appearance, the recent files list and the text index (B3-21), the update
 * check (#64), and what the app keeps on this computer. Every change applies and is saved at once; there is nothing to
 * confirm.
 */
export function SettingsDialog({
  open,
  onOpenChange,
  recentApi,
  updatesApi,
  ocrApi,
  fontsApi,
  passwordsApi,
  sensitiveApi,
  signaturesApi,
  signingApi,
}: SettingsDialogProps) {
  const t = strings.settings;
  const shared = useSettings();
  const textIndex = useTextIndex();
  const [theme, setTheme] = useTheme();
  const [notice, setNotice] = useState<string | null>(null);
  const [languageChanged, setLanguageChanged] = useState(false);
  const [authorDraft, setAuthorDraft] = useState(shared?.settings.authorName ?? "");
  const [authorError, setAuthorError] = useState<string | null>(null);
  const appearanceId = useId();
  const languageId = useId();
  const authorSectionId = useId();
  const authorInputId = useId();
  const authorNoteId = useId();
  const authorErrorId = useId();
  const recentId = useId();
  const dataId = useId();

  // Every time it opens, old notices are gone and the display name input syncs to saved settings.
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setNotice(null);
      setLanguageChanged(false);
      setAuthorDraft(shared?.settings.authorName ?? "");
      setAuthorError(null);
    }
  }

  const run = (action: () => Promise<void>, done: string) => {
    setNotice(null);
    action().then(
      () => setNotice(done),
      () => setNotice(t.failed),
    );
  };

  const systemLanguage = getSystemLanguage();
  const systemLanguageLabel = systemLanguage === "en" ? t.languageEn : t.languageZhTw;

  const languageOptionLabel = (option: LanguagePreference) => {
    switch (option) {
      case "zh-TW":
        return t.languageZhTw;
      case "en":
        return t.languageEn;
      case "system":
        return t.languageSystem(systemLanguageLabel);
    }
  };

  const recording = shared?.settings.recordRecentFiles ?? true;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] overflow-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.description}</DialogDescription>
        </DialogHeader>

        <section aria-labelledby={appearanceId} className="space-y-2">
          <h3 id={appearanceId} className="text-sm font-medium">
            {t.appearance}
          </h3>
          <div role="radiogroup" aria-labelledby={appearanceId} className="space-y-1 text-sm">
            {THEMES.map((option) => (
              <label key={option} className="flex items-center gap-2">
                <input
                  type="radio"
                  name="theme"
                  checked={theme === option}
                  onChange={() => setTheme(option)}
                />
                {t.themes[option]}
              </label>
            ))}
          </div>
        </section>

        <section aria-labelledby={languageId} className="space-y-2">
          <h3 id={languageId} className="text-sm font-medium">
            {t.languageTitle}
          </h3>
          <div role="radiogroup" aria-labelledby={languageId} className="space-y-1 text-sm">
            {LANGUAGES.map((option) => (
              <label key={option} className="flex items-center gap-2">
                <input
                  type="radio"
                  name="language"
                  checked={(shared?.settings.language ?? "system") === option}
                  onChange={() => {
                    if (shared && (shared.settings.language ?? "system") !== option) {
                      shared.update({ language: option });
                      setLanguageChanged(true);
                    }
                  }}
                />
                {languageOptionLabel(option)}
              </label>
            ))}
          </div>
          {languageChanged && (
            <p className="text-xs text-muted-foreground">{t.restartRequired}</p>
          )}
        </section>

        {shared && (
          <section aria-labelledby={authorSectionId} className="space-y-2">
            <h3 id={authorSectionId} className="text-sm font-medium">
              {t.authorNameTitle}
            </h3>
            <div className="space-y-1.5 text-sm">
              <label htmlFor={authorInputId} className="sr-only">
                {t.authorNameLabel}
              </label>
              <input
                id={authorInputId}
                type="text"
                value={authorDraft}
                placeholder={t.authorNamePlaceholder}
                aria-invalid={authorError !== null}
                aria-describedby={authorError ? `${authorNoteId} ${authorErrorId}` : authorNoteId}
                onChange={(event) => {
                  const next = event.target.value;
                  setAuthorDraft(next);
                  const problem = authorNameProblem(next);
                  if (problem === "tooLong") {
                    setAuthorError(t.authorNameTooLong(LIMITS.maxAuthorNameChars));
                  } else if (problem === "invalid") {
                    setAuthorError(t.authorNameInvalid);
                  } else {
                    setAuthorError(null);
                    shared.update({ authorName: next.trim() });
                  }
                }}
                onBlur={() => {
                  if (authorError === null) {
                    const trimmed = authorDraft.trim();
                    if (trimmed !== authorDraft) setAuthorDraft(trimmed);
                  }
                }}
                className="h-8 w-full rounded-md border border-input bg-background px-2.5 text-sm text-foreground placeholder:text-muted-foreground focus-visible:outline-2 focus-visible:outline-ring aria-invalid:border-destructive"
              />
              <p id={authorNoteId} className="text-xs text-muted-foreground">
                {t.authorNameNote}
              </p>
              {authorError && (
                <p id={authorErrorId} role="alert" className="text-xs text-destructive">
                  {authorError}
                </p>
              )}
            </div>
          </section>
        )}

        {shared && recentApi && (
          <section aria-labelledby={recentId} className="space-y-2">
            <h3 id={recentId} className="text-sm font-medium">
              {t.recent}
            </h3>
            <label className="flex items-start gap-2 text-sm">
              <input
                type="checkbox"
                className="mt-1"
                checked={recording}
                onChange={(event) => shared.update({ recordRecentFiles: event.target.checked })}
              />
              <span>
                {t.record}
                <span className="block text-xs text-muted-foreground">{t.recordNote}</span>
              </span>
            </label>
            <div className="flex flex-wrap gap-2">
              <Button variant="outline" size="sm" onClick={() => run(() => recentApi.clear(), t.listCleared)}>
                {t.clearList}
              </Button>
              <Button
                variant="outline"
                size="sm"
                onClick={() => run(() => recentApi.clearExclusions(), t.exclusionsCleared)}
              >
                {t.clearExclusions}
              </Button>
            </div>
            <p role="status" className="min-h-4 text-xs text-muted-foreground">
              {notice}
            </p>
          </section>
        )}

        {recentApi && textIndex && <TextIndexSection api={textIndex.api} />}

        {ocrApi && <OcrSection api={ocrApi} />}

        {fontsApi && <FontsSection api={fontsApi} />}

        {(signaturesApi || signingApi) && <SignaturesSection api={signaturesApi} certificateApi={signingApi} />}

        {passwordsApi && <PasswordsSection api={passwordsApi} />}

        {sensitiveApi && <SensitiveSection api={sensitiveApi} />}

        {updatesApi && <UpdatesSection api={updatesApi} />}

        <section aria-labelledby={dataId} className="space-y-2 text-sm">
          <h3 id={dataId} className="font-medium">
            {t.dataTitle}
          </h3>
          <ul className="list-disc space-y-1 pl-5 text-muted-foreground">
            {t.dataItems.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
          <p className="text-muted-foreground">{t.dataLocation}</p>
        </section>

        {shared?.saveFailed && (
          <p role="alert" className="text-sm text-destructive">
            {t.saveFailed}
          </p>
        )}
      </DialogContent>
    </Dialog>
  );
}
