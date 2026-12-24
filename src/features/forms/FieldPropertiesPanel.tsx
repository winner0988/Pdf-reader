// Right-side inspector panel for Form Edit Mode (B7-05, #687, ADR 0030):
// - "Properties" tab: clearly separates whole-field (field-level) and this-widget (widget-level)
//   attributes, shows only attributes applicable to the selected field's kind, displays "Other
//   (unchanged)" for unrecognized PDF values, warns on empty tooltips and existing scripts, validates
//   and preserves user inputs on error, lets radio buttons add another button to the group, and lets
//   combo/list boxes add, remove, and reorder options.
// - "Tab Order" tab: embeds TabOrderPanel for the current page.

import { ArrowDown, ArrowUp, Plus, Trash2, X } from "lucide-react";
import { useId, useState, type FormEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  BORDER_STYLES,
  buildFieldPropertiesPatch,
  draftFromField,
  FIELD_FONTS,
  isPatchEmpty,
  TEXT_ALIGNS,
  validateFieldDraft,
  type ColorDraft,
  type FieldDraft,
} from "@/features/forms/formEditModel";
import { TabOrderPanel } from "@/features/forms/TabOrderPanel";
import type { PageSize } from "@/features/shell/model";
import { strings } from "@/i18n";
import {
  LIMITS,
  type EditableFormField,
  type FieldBorderStyle,
  type FieldFont,
  type FieldId,
  type FieldOption,
  type FieldPropertiesPatch,
  type Rect,
  type TextAlign,
} from "@/ipc/generated/contract";

const t = strings.forms.editMode;
const f = t.fields;

export type FormInspectorTab = "properties" | "tabOrder";

type FieldPropertiesPanelProps = {
  activeTab: FormInspectorTab;
  onTabChange: (tab: FormInspectorTab) => void;
  /** 1-based current page number (for Tab order panel). */
  currentPage: number;
  pageFields: readonly EditableFormField[];
  selectedField: EditableFormField | null;
  selectedPageSize: PageSize | null;
  busy: boolean;
  onSelectField: (id: FieldId) => void;
  onUpdateField: (fieldId: FieldId, patch: FieldPropertiesPatch) => Promise<void>;
  onMoveField: (fieldId: FieldId, rect: Rect) => Promise<void>;
  onDeleteField: (fieldId: FieldId) => Promise<void>;
  onAddRadioToGroup: (field: EditableFormField) => Promise<void>;
  onReorderTabOrder: (orderedIds: FieldId[]) => Promise<void>;
  onAlreadySorted?: () => void;
  onClose: () => void;
};

export function FieldPropertiesPanel({
  activeTab,
  onTabChange,
  currentPage,
  pageFields,
  selectedField,
  selectedPageSize,
  busy,
  onSelectField,
  onUpdateField,
  onMoveField,
  onDeleteField,
  onAddRadioToGroup,
  onReorderTabOrder,
  onAlreadySorted,
  onClose,
}: FieldPropertiesPanelProps) {
  const [tabOrderError, setTabOrderError] = useState<string | null>(null);

  const handleReorder = (ids: FieldId[]) => {
    setTabOrderError(null);
    void onReorderTabOrder(ids).catch(() => {
      setTabOrderError(t.errors.tabOrderFailed);
    });
  };

  return (
    <aside
      aria-label={t.panelLabel}
      data-form-edit-panel=""
      className="flex w-80 shrink-0 flex-col border-l bg-background text-foreground"
    >
      <div className="flex items-center justify-between gap-1 border-b px-2 py-1.5">
        <div role="tablist" aria-label={t.panelLabel} className="flex items-center gap-1">
          <Button
            type="button"
            role="tab"
            size="xs"
            variant={activeTab === "properties" ? "secondary" : "ghost"}
            aria-selected={activeTab === "properties"}
            onClick={() => onTabChange("properties")}
          >
            {t.tabProperties}
          </Button>
          <Button
            type="button"
            role="tab"
            size="xs"
            variant={activeTab === "tabOrder" ? "secondary" : "ghost"}
            aria-selected={activeTab === "tabOrder"}
            onClick={() => onTabChange("tabOrder")}
          >
            {t.tabOrder}
          </Button>
        </div>
        <Button
          type="button"
          variant="ghost"
          size="icon-xs"
          aria-label={t.exitMode}
          onClick={onClose}
        >
          <X className="size-3.5" aria-hidden />
        </Button>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto p-3">
        {activeTab === "tabOrder" ? (
          <TabOrderPanel
            pageNumber={currentPage}
            fields={pageFields}
            selectedId={selectedField?.id ?? null}
            busy={busy}
            error={tabOrderError}
            onSelect={onSelectField}
            onReorder={handleReorder}
            onAlreadySorted={onAlreadySorted}
          />
        ) : selectedField ? (
          <SelectedFieldEditor
            key={`${selectedField.id}:${JSON.stringify(selectedField)}`}
            field={selectedField}
            pageFields={pageFields}
            pageSize={selectedPageSize}
            busy={busy}
            onUpdateField={onUpdateField}
            onMoveField={onMoveField}
            onDeleteField={onDeleteField}
            onAddRadioToGroup={onAddRadioToGroup}
          />
        ) : (
          <p className="text-xs text-muted-foreground">{t.noSelection}</p>
        )}
      </div>
    </aside>
  );
}

type SelectedFieldEditorProps = {
  field: EditableFormField;
  pageFields: readonly EditableFormField[];
  pageSize: PageSize | null;
  busy: boolean;
  onUpdateField: (fieldId: FieldId, patch: FieldPropertiesPatch) => Promise<void>;
  onMoveField: (fieldId: FieldId, rect: Rect) => Promise<void>;
  onDeleteField: (fieldId: FieldId) => Promise<void>;
  onAddRadioToGroup: (field: EditableFormField) => Promise<void>;
};

const INPUT_CLS =
  "h-7 w-full rounded border border-input bg-background px-2 text-xs text-foreground focus-visible:outline-2 focus-visible:outline-primary disabled:opacity-50";
const SELECT_CLS =
  "h-7 w-full rounded border border-input bg-background px-1.5 text-xs text-foreground focus-visible:outline-2 focus-visible:outline-primary disabled:opacity-50";

function roundPt(n: number): string {
  return String(Math.round(n * 10) / 10);
}

function SelectedFieldEditor({
  field,
  pageFields,
  pageSize,
  busy,
  onUpdateField,
  onMoveField,
  onDeleteField,
  onAddRadioToGroup,
}: SelectedFieldEditorProps) {
  const idPrefix = useId();
  const [draft, setDraft] = useState<FieldDraft>(() => draftFromField(field));
  const [error, setError] = useState<string | null>(null);
  const [newOptLabel, setNewOptLabel] = useState("");
  const [newOptValue, setNewOptValue] = useState("");
  const [posX, setPosX] = useState(() => roundPt(field.rect.x0));
  const [posY, setPosY] = useState(() => roundPt(field.rect.y0));
  const [posW, setPosW] = useState(() => roundPt(field.rect.x1 - field.rect.x0));
  const [posH, setPosH] = useState(() => roundPt(field.rect.y1 - field.rect.y0));
  const [posError, setPosError] = useState<string | null>(null);

  const patch = buildFieldPropertiesPatch(field, draft);
  const hasChanges = !isPatchEmpty(patch);

  const set = <K extends keyof FieldDraft>(key: K, value: FieldDraft[K]) => {
    setDraft((prev) => ({ ...prev, [key]: value }));
    setError(null);
  };

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    const validationError = validateFieldDraft(field, draft, pageFields);
    if (validationError) {
      setError(validationError);
      return;
    }
    const nextPatch = buildFieldPropertiesPatch(field, draft);
    if (isPatchEmpty(nextPatch)) return;
    setError(null);
    void onUpdateField(field.id, nextPatch).catch(() => {
      // Keep the user's draft inputs intact when the worker rejects the edit.
      setError(t.errors.applyFailed);
    });
  };

  const handleApplyPosition = () => {
    if (busy || !pageSize) return;
    const x = Number(posX);
    const y = Number(posY);
    const w = Number(posW);
    const h = Number(posH);
    const valid =
      Number.isFinite(x) &&
      Number.isFinite(y) &&
      Number.isFinite(w) &&
      Number.isFinite(h) &&
      x >= 0 &&
      y >= 0 &&
      w >= LIMITS.minFieldSidePt &&
      h >= LIMITS.minFieldSidePt &&
      x + w <= pageSize.widthPt + 0.01 &&
      y + h <= pageSize.heightPt + 0.01;
    if (!valid) {
      setPosError(t.errors.positionInvalid(LIMITS.minFieldSidePt));
      return;
    }
    setPosError(null);
    const rect: Rect = {
      x0: x,
      y0: y,
      x1: Math.min(x + w, pageSize.widthPt),
      y1: Math.min(y + h, pageSize.heightPt),
    };
    void onMoveField(field.id, rect).catch(() => {
      setPosError(t.errors.moveFailed);
    });
  };

  const addOption = () => {
    const label = newOptLabel.trim();
    const value = newOptValue.trim() || label;
    if (!label && !value) return;
    const finalLabel = label || value;
    const next: FieldOption = { label: finalLabel, value };
    set("options", [...draft.options, next]);
    setNewOptLabel("");
    setNewOptValue("");
  };

  const moveOption = (index: number, delta: -1 | 1) => {
    const to = index + delta;
    if (to < 0 || to >= draft.options.length) return;
    const next = [...draft.options];
    const [item] = next.splice(index, 1);
    next.splice(to, 0, item!);
    set("options", next);
  };

  const removeOption = (index: number) => {
    const removed = draft.options[index];
    const next = draft.options.filter((_, i) => i !== index);
    setDraft((prev) => ({
      ...prev,
      options: next,
      defaultValue:
        removed &&
        prev.defaultValue === removed.value &&
        !(field.kind === "combo" && prev.editable) &&
        !next.some((o) => o.value === removed.value)
          ? ""
          : prev.defaultValue,
    }));
    setError(null);
  };

  const isText = field.kind === "text";
  const isButton = field.kind === "checkbox" || field.kind === "radio";
  const isChoice = field.kind === "combo" || field.kind === "list";
  const isSignature = field.kind === "signature";

  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-4" noValidate>
      <div className="flex items-center justify-between text-xs">
        <span className="text-muted-foreground">{f.kind}</span>
        <span className="rounded bg-muted px-1.5 py-0.5 font-medium">{t.kinds[field.kind]}</span>
      </div>

      {field.hasScript && (
        <p
          role="note"
          data-field-script-notice=""
          className="rounded border border-amber-500/40 bg-amber-500/10 px-2 py-1.5 text-xs text-foreground"
        >
          {t.scriptNotice}
        </p>
      )}

      {/* 1. Field-level (whole field) section */}
      <fieldset className="flex flex-col gap-2.5 rounded-md border p-2.5" data-field-level-section="">
        <legend className="px-1 text-[11px] font-semibold text-foreground">{t.fieldSectionTitle}</legend>

        {field.widgetCount > 1 && (
          <p role="note" className="text-[11px] text-muted-foreground">
            {t.multiWidgetNotice(field.widgetCount)}
          </p>
        )}

        <div className="flex flex-col gap-1">
          <label htmlFor={`${idPrefix}-name`} className="text-[11px] font-medium">
            {f.name}
          </label>
          {field.ancestorPrefix && (
            <span className="text-[11px] text-muted-foreground">{f.ancestorPrefix(field.ancestorPrefix)}</span>
          )}
          <input
            id={`${idPrefix}-name`}
            type="text"
            className={INPUT_CLS}
            value={draft.name}
            disabled={busy}
            onChange={(e) => set("name", e.target.value)}
          />
        </div>

        <div className="flex flex-col gap-1">
          <label htmlFor={`${idPrefix}-tooltip`} className="text-[11px] font-medium">
            {f.tooltip}
          </label>
          <input
            id={`${idPrefix}-tooltip`}
            type="text"
            className={INPUT_CLS}
            value={draft.tooltip}
            disabled={busy}
            onChange={(e) => set("tooltip", e.target.value)}
          />
          {draft.tooltip.trim() === "" && (
            <p
              role="note"
              data-tooltip-empty-warning=""
              className="text-[11px] text-amber-700 dark:text-amber-400"
            >
              {t.tooltipEmptyWarning}
            </p>
          )}
        </div>

        <div className="flex flex-wrap gap-x-4 gap-y-1.5 text-xs">
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={draft.readOnly}
              disabled={busy}
              onChange={(e) => set("readOnly", e.target.checked)}
            />
            {f.readOnly}
          </label>
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={draft.required}
              disabled={busy}
              onChange={(e) => set("required", e.target.checked)}
            />
            {f.required}
          </label>
        </div>

        {isText && (
          <>
            {field.password ? (
              <p role="note" className="text-[11px] text-muted-foreground">
                {t.passwordDefaultNotice}
              </p>
            ) : (
              <div className="flex flex-col gap-1">
                <label htmlFor={`${idPrefix}-default`} className="text-[11px] font-medium">
                  {f.defaultValue}
                </label>
                {draft.multiline ? (
                  <textarea
                    id={`${idPrefix}-default`}
                    rows={3}
                    className="w-full rounded border border-input bg-background px-2 py-1 text-xs text-foreground focus-visible:outline-2 focus-visible:outline-primary"
                    value={draft.defaultValue}
                    disabled={busy}
                    onChange={(e) => set("defaultValue", e.target.value)}
                  />
                ) : (
                  <input
                    id={`${idPrefix}-default`}
                    type="text"
                    className={INPUT_CLS}
                    value={draft.defaultValue}
                    disabled={busy}
                    onChange={(e) => set("defaultValue", e.target.value)}
                  />
                )}
              </div>
            )}

            <div className="flex flex-col gap-1">
              <label htmlFor={`${idPrefix}-maxlen`} className="text-[11px] font-medium">
                {f.maxLen}
              </label>
              <input
                id={`${idPrefix}-maxlen`}
                type="number"
                min={1}
                max={LIMITS.maxFieldMaxLen}
                step={1}
                placeholder={field.maxLen === "other" ? t.otherUnchanged : undefined}
                className={INPUT_CLS}
                value={draft.maxLen}
                disabled={busy}
                onChange={(e) => {
                  setDraft((prev) => ({ ...prev, maxLen: e.target.value, maxLenTouched: true }));
                  setError(null);
                }}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor={`${idPrefix}-align`} className="text-[11px] font-medium">
                {f.align}
              </label>
              <select
                id={`${idPrefix}-align`}
                className={SELECT_CLS}
                value={draft.align}
                disabled={busy}
                onChange={(e) => set("align", e.target.value as TextAlign | "other")}
              >
                {field.align === null && <option value="other">{t.otherUnchanged}</option>}
                {TEXT_ALIGNS.map((align) => (
                  <option key={align} value={align}>
                    {t.aligns[align]}
                  </option>
                ))}
              </select>
            </div>

            <div className="grid grid-cols-2 gap-1.5 text-xs">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={draft.multiline}
                  disabled={busy}
                  onChange={(e) => {
                    const checked = e.target.checked;
                    setDraft((prev) => ({
                      ...prev,
                      multiline: checked,
                      comb: checked ? false : prev.comb,
                    }));
                    setError(null);
                  }}
                />
                {f.multiline}
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={draft.comb}
                  disabled={busy}
                  onChange={(e) => {
                    const checked = e.target.checked;
                    setDraft((prev) => ({
                      ...prev,
                      comb: checked,
                      multiline: checked ? false : prev.multiline,
                    }));
                    setError(null);
                  }}
                />
                {f.comb}
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={draft.doNotScroll}
                  disabled={busy}
                  onChange={(e) => set("doNotScroll", e.target.checked)}
                />
                {f.doNotScroll}
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={draft.doNotSpellCheck}
                  disabled={busy}
                  onChange={(e) => set("doNotSpellCheck", e.target.checked)}
                />
                {f.doNotSpellCheck}
              </label>
            </div>
          </>
        )}

        {isButton && (
          <>
            <label className="flex items-center gap-1.5 text-xs">
              <input
                type="checkbox"
                checked={draft.checked}
                disabled={busy}
                onChange={(e) => set("checked", e.target.checked)}
              />
              {field.kind === "radio" ? f.radioChecked : f.checked}
            </label>
            {field.kind === "radio" && (
              <Button
                type="button"
                variant="outline"
                size="xs"
                disabled={busy}
                onClick={() => void onAddRadioToGroup(field)}
                className="justify-center gap-1"
              >
                <Plus className="size-3.5" aria-hidden />
                {f.addRadioToGroup}
              </Button>
            )}
          </>
        )}

        {isChoice && (
          <>
            {field.kind === "combo" && (
              <label className="flex items-center gap-1.5 text-xs">
                <input
                  type="checkbox"
                  checked={draft.editable}
                  disabled={busy}
                  onChange={(e) => set("editable", e.target.checked)}
                />
                {f.editable}
              </label>
            )}

            <div className="flex flex-col gap-1.5">
              <span className="text-[11px] font-medium">{f.options}</span>
              {draft.options.length === 0 ? (
                <p className="text-[11px] text-muted-foreground">{f.noOptions}</p>
              ) : (
                <ul className="flex flex-col gap-1" aria-label={f.options}>
                  {draft.options.map((opt, idx) => (
                    <li
                      key={`${idx}-${opt.value}-${opt.label}`}
                      className="flex items-center gap-1 rounded border bg-muted/30 px-1.5 py-0.5 text-xs"
                    >
                      <span className="min-w-0 flex-1 truncate">
                        {opt.label}
                        {opt.value !== opt.label && (
                          <span className="ml-1 text-[10px] text-muted-foreground">({opt.value})</span>
                        )}
                      </span>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={f.moveOptionUp(opt.label)}
                        disabled={busy || idx === 0}
                        onClick={() => moveOption(idx, -1)}
                      >
                        <ArrowUp className="size-3" aria-hidden />
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={f.moveOptionDown(opt.label)}
                        disabled={busy || idx === draft.options.length - 1}
                        onClick={() => moveOption(idx, 1)}
                      >
                        <ArrowDown className="size-3" aria-hidden />
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={f.removeOption(opt.label)}
                        disabled={busy}
                        onClick={() => removeOption(idx)}
                      >
                        <Trash2 className="size-3" aria-hidden />
                      </Button>
                    </li>
                  ))}
                </ul>
              )}
              <div className="flex flex-col gap-1">
                <input
                  type="text"
                  aria-label={f.optionLabel}
                  placeholder={f.optionLabel}
                  className={INPUT_CLS}
                  value={newOptLabel}
                  disabled={busy}
                  onChange={(e) => setNewOptLabel(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      addOption();
                    }
                  }}
                />
                <input
                  type="text"
                  aria-label={f.optionValue}
                  placeholder={f.optionValue}
                  className={INPUT_CLS}
                  value={newOptValue}
                  disabled={busy}
                  onChange={(e) => setNewOptValue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      addOption();
                    }
                  }}
                />
                <Button
                  type="button"
                  variant="outline"
                  size="xs"
                  disabled={busy || (newOptLabel.trim() === "" && newOptValue.trim() === "")}
                  onClick={addOption}
                >
                  {f.addOption}
                </Button>
              </div>
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor={`${idPrefix}-choice-default`} className="text-[11px] font-medium">
                {f.defaultValue}
              </label>
              {field.kind === "combo" && draft.editable ? (
                <input
                  id={`${idPrefix}-choice-default`}
                  type="text"
                  className={INPUT_CLS}
                  value={draft.defaultValue}
                  disabled={busy}
                  onChange={(e) => set("defaultValue", e.target.value)}
                />
              ) : (
                <select
                  id={`${idPrefix}-choice-default`}
                  className={SELECT_CLS}
                  value={draft.defaultValue}
                  disabled={busy}
                  onChange={(e) => set("defaultValue", e.target.value)}
                >
                  <option value="">{f.defaultValueNone}</option>
                  {draft.options.map((opt, idx) => (
                    <option key={`${idx}-${opt.value}`} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              )}
            </div>
          </>
        )}
      </fieldset>

      {/* 2. Widget-level (this widget only) section */}
      <fieldset className="flex flex-col gap-2.5 rounded-md border p-2.5" data-widget-level-section="">
        <legend className="px-1 text-[11px] font-semibold text-foreground">{t.widgetSectionTitle}</legend>

        <div className="flex flex-wrap gap-x-4 gap-y-1.5 text-xs">
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={draft.print}
              disabled={busy}
              onChange={(e) => set("print", e.target.checked)}
            />
            {f.print}
          </label>
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={draft.hidden}
              disabled={busy}
              onChange={(e) => set("hidden", e.target.checked)}
            />
            {f.hidden}
          </label>
        </div>

        {isButton && (
          <div className="flex flex-col gap-1">
            <label htmlFor={`${idPrefix}-export`} className="text-[11px] font-medium">
              {f.exportValue}
            </label>
            <input
              id={`${idPrefix}-export`}
              type="text"
              placeholder={field.exportValue === null ? t.otherUnchanged : undefined}
              className={INPUT_CLS}
              value={draft.exportValue}
              disabled={busy}
              onChange={(e) => {
                setDraft((prev) => ({
                  ...prev,
                  exportValue: e.target.value,
                  exportValueTouched: true,
                }));
                setError(null);
              }}
            />
          </div>
        )}

        <ColorFieldControl
          id={`${idPrefix}-border-color`}
          label={f.borderColor}
          pickerLabel={f.borderColorValue}
          allowOther={field.borderColor === "other"}
          value={draft.borderColor}
          disabled={busy}
          onChange={(next) => set("borderColor", next)}
        />

        <ColorFieldControl
          id={`${idPrefix}-bg-color`}
          label={f.backgroundColor}
          pickerLabel={f.backgroundColorValue}
          allowOther={field.backgroundColor === "other"}
          value={draft.backgroundColor}
          disabled={busy}
          onChange={(next) => set("backgroundColor", next)}
        />

        <div className="grid grid-cols-2 gap-2">
          <div className="flex flex-col gap-1">
            <label htmlFor={`${idPrefix}-bw`} className="text-[11px] font-medium">
              {f.borderWidth}
            </label>
            <input
              id={`${idPrefix}-bw`}
              type="number"
              min={LIMITS.minFieldBorderWidthPt}
              max={LIMITS.maxFieldBorderWidthPt}
              step={0.5}
              placeholder={field.borderWidth === null ? t.otherUnchanged : undefined}
              className={INPUT_CLS}
              value={draft.borderWidth}
              disabled={busy}
              onChange={(e) => set("borderWidth", e.target.value)}
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor={`${idPrefix}-bs`} className="text-[11px] font-medium">
              {f.borderStyle}
            </label>
            <select
              id={`${idPrefix}-bs`}
              className={SELECT_CLS}
              value={draft.borderStyle}
              disabled={busy}
              onChange={(e) => set("borderStyle", e.target.value as FieldBorderStyle | "other")}
            >
              {field.borderStyle === null && <option value="other">{t.otherUnchanged}</option>}
              {BORDER_STYLES.map((style) => (
                <option key={style} value={style}>
                  {t.borderStyles[style]}
                </option>
              ))}
            </select>
          </div>
        </div>

        {!isSignature && (
          <>
            <div className="grid grid-cols-2 gap-2">
              <div className="flex flex-col gap-1">
                <label htmlFor={`${idPrefix}-font`} className="text-[11px] font-medium">
                  {f.font}
                </label>
                <select
                  id={`${idPrefix}-font`}
                  className={SELECT_CLS}
                  value={draft.font}
                  disabled={busy}
                  onChange={(e) => set("font", e.target.value as FieldFont | "other")}
                >
                  {field.font === null && <option value="other">{t.otherUnchanged}</option>}
                  {FIELD_FONTS.map((font) => (
                    <option key={font} value={font}>
                      {t.fonts[font]}
                    </option>
                  ))}
                </select>
              </div>

              <div className="flex flex-col gap-1">
                <label htmlFor={`${idPrefix}-fs`} className="text-[11px] font-medium">
                  {f.fontSize}
                </label>
                <input
                  id={`${idPrefix}-fs`}
                  type="number"
                  min={0}
                  max={LIMITS.maxFieldFontSizePt}
                  step={1}
                  placeholder={field.fontSize === null ? t.otherUnchanged : undefined}
                  className={INPUT_CLS}
                  value={draft.fontSize}
                  disabled={busy}
                  onChange={(e) => set("fontSize", e.target.value)}
                />
              </div>
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor={`${idPrefix}-tc`} className="text-[11px] font-medium">
                {f.textColor}
              </label>
              <div className="flex items-center gap-1.5">
                {field.textColor === "other" ? (
                  <select
                    id={`${idPrefix}-tc`}
                    className={SELECT_CLS}
                    value={draft.textColor.mode}
                    disabled={busy}
                    onChange={(e) =>
                      set("textColor", {
                        ...draft.textColor,
                        mode: e.target.value as "rgb" | "other",
                      })
                    }
                  >
                    <option value="other">{t.otherUnchanged}</option>
                    <option value="rgb">{t.customColor}</option>
                  </select>
                ) : null}
                {draft.textColor.mode === "rgb" && (
                  <input
                    id={field.textColor === "other" ? undefined : `${idPrefix}-tc`}
                    type="color"
                    aria-label={f.textColorValue}
                    className="h-7 w-10 shrink-0 cursor-pointer rounded border border-input bg-background p-0.5"
                    value={draft.textColor.hex}
                    disabled={busy}
                    onChange={(e) => set("textColor", { mode: "rgb", hex: e.target.value })}
                  />
                )}
              </div>
            </div>
          </>
        )}

        {pageSize && (
          <div className="flex flex-col gap-1.5 border-t pt-2">
            <span className="text-[11px] font-medium">{f.positionTitle}</span>
            <div className="grid grid-cols-2 gap-1.5">
              <label className="flex items-center gap-1 text-[11px]">
                <span className="w-4 text-muted-foreground">{f.posX}</span>
                <input
                  type="number"
                  step={1}
                  aria-label={f.posX}
                  className={INPUT_CLS}
                  value={posX}
                  disabled={busy}
                  onChange={(e) => {
                    setPosX(e.target.value);
                    setPosError(null);
                  }}
                />
              </label>
              <label className="flex items-center gap-1 text-[11px]">
                <span className="w-4 text-muted-foreground">{f.posY}</span>
                <input
                  type="number"
                  step={1}
                  aria-label={f.posY}
                  className={INPUT_CLS}
                  value={posY}
                  disabled={busy}
                  onChange={(e) => {
                    setPosY(e.target.value);
                    setPosError(null);
                  }}
                />
              </label>
              <label className="flex items-center gap-1 text-[11px]">
                <span className="w-4 text-muted-foreground">{f.posW}</span>
                <input
                  type="number"
                  step={1}
                  aria-label={f.posW}
                  className={INPUT_CLS}
                  value={posW}
                  disabled={busy}
                  onChange={(e) => {
                    setPosW(e.target.value);
                    setPosError(null);
                  }}
                />
              </label>
              <label className="flex items-center gap-1 text-[11px]">
                <span className="w-4 text-muted-foreground">{f.posH}</span>
                <input
                  type="number"
                  step={1}
                  aria-label={f.posH}
                  className={INPUT_CLS}
                  value={posH}
                  disabled={busy}
                  onChange={(e) => {
                    setPosH(e.target.value);
                    setPosError(null);
                  }}
                />
              </label>
            </div>
            {posError && (
              <p role="alert" className="text-[11px] text-destructive">
                {posError}
              </p>
            )}
            <Button type="button" variant="outline" size="xs" disabled={busy} onClick={handleApplyPosition}>
              {f.applyPosition}
            </Button>
          </div>
        )}
      </fieldset>

      {error && (
        <p
          role="alert"
          data-field-edit-error=""
          className="rounded border border-destructive/40 bg-destructive/10 px-2 py-1.5 text-xs text-destructive"
        >
          {error}
        </p>
      )}

      <div className="flex items-center gap-2">
        <Button type="submit" size="sm" disabled={busy || !hasChanges} className="flex-1">
          {t.applyProperties}
        </Button>
        <Button
          type="button"
          variant="destructive"
          size="sm"
          disabled={busy}
          onClick={() => void onDeleteField(field.id)}
        >
          {t.deleteField}
        </Button>
      </div>
    </form>
  );
}

function ColorFieldControl({
  id,
  label,
  pickerLabel,
  allowOther,
  value,
  disabled,
  onChange,
}: {
  id: string;
  label: string;
  pickerLabel: string;
  allowOther: boolean;
  value: ColorDraft;
  disabled: boolean;
  onChange: (next: ColorDraft) => void;
}) {
  return (
    <div className="flex flex-col gap-1">
      <label htmlFor={id} className="text-[11px] font-medium">
        {label}
      </label>
      <div className="flex items-center gap-1.5">
        <select
          id={id}
          className={SELECT_CLS}
          value={value.mode}
          disabled={disabled}
          onChange={(e) => onChange({ ...value, mode: e.target.value as ColorDraft["mode"] })}
        >
          {allowOther && <option value="other">{t.otherUnchanged}</option>}
          <option value="transparent">{t.transparent}</option>
          <option value="rgb">{t.customColor}</option>
        </select>
        {value.mode === "rgb" && (
          <input
            type="color"
            aria-label={pickerLabel}
            className="h-7 w-10 shrink-0 cursor-pointer rounded border border-input bg-background p-0.5"
            value={value.hex}
            disabled={disabled}
            onChange={(e) => onChange({ mode: "rgb", hex: e.target.value })}
          />
        )}
      </div>
    </div>
  );
}
