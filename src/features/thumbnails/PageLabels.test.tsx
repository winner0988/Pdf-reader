import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { cleanPrefix, labelPrefix, labelProblem, LAST_LETTERS, pageLabel, type LabelForm } from "@/features/thumbnails/pageLabels";
import { PageLabelsDialog } from "@/features/thumbnails/PageLabelsDialog";
import { selectionAfter } from "@/features/thumbnails/selection";
import { Thumbnails, type PageEditing } from "@/features/thumbnails/Thumbnails";
import { strings } from "@/i18n";
import { LIMITS, type PageLabelStyle } from "@/ipc/generated/contract";

const t = strings.pages.labels;
const LETTER = { widthPt: 612, heightPt: 792 };

describe("the labels of pages", () => {
  it("writes them as the worker does", () => {
    const labels = (style: PageLabelStyle, numbers: number[]) => numbers.map((number) => pageLabel(style, "", number));
    expect(labels("decimal", [1, 10])).toEqual(["1", "10"]);
    expect(labels("lowerRoman", [1, 4, 9, 14, 40, 90, 400, 1994, 3999, 4000])).toEqual(
      ["i", "iv", "ix", "xiv", "xl", "xc", "cd", "mcmxciv", "mmmcmxcix", "4000"],
    );
    expect(labels("upperRoman", [8])).toEqual(["VIII"]);
    expect(labels("lowerAlpha", [1, 26, 27, 52, 53])).toEqual(["a", "z", "aa", "zz", "aaa"]);
    expect(labels("upperAlpha", [28])).toEqual(["BB"]);
    expect(pageLabel("decimal", "A-", 3)).toBe("A-3");
    expect(pageLabel("none", "封面", 3)).toBe("封面");
  });

  it("finds what is wrong, as the contract does", () => {
    const form: LabelForm = { first: 1, last: 4, style: "decimal", prefix: "", start: 1 };
    const problem = (change: Partial<LabelForm>) => labelProblem({ ...form, ...change }, 12);
    expect(problem({})).toBeNull();
    for (const range of [{ first: 0 }, { last: 13 }, { first: 5 }, { first: Number.NaN }, { last: Number.NaN }]) {
      expect(problem(range)).toBe("range");
    }
    for (const start of [0, Number.NaN, LIMITS.maxPageLabelStart + 1]) expect(problem({ start })).toBe("start");
    expect(problem({ style: "none", prefix: " " })).toBe("noPrefix");
    expect(problem({ style: "none", prefix: "封面" })).toBeNull();
    // Bytes, not characters: 64 are the most.
    expect(problem({ prefix: "x".repeat(63), last: 9 })).toBeNull();
    expect(problem({ prefix: "x".repeat(63), last: 10 })).toBe("tooLong");
    expect(problem({ prefix: "頁".repeat(21) })).toBeNull();
    expect(problem({ prefix: "頁".repeat(22) })).toBe("tooLong");
    expect(problem({ style: "lowerRoman", prefix: "x".repeat(61), last: 10 })).toBe("tooLong"); // viii
    expect(problem({ style: "lowerAlpha", last: 1, start: 26 * 64 })).toBeNull();
    expect(problem({ style: "lowerAlpha", last: 1, start: 26 * 64, prefix: "x" })).toBe("tooLong");
    expect(problem({ style: "lowerAlpha", last: 2, start: 26 * 64 })).toBe("pastLetters");
    expect(problem({ style: "upperAlpha", start: LIMITS.maxPageLabelStart })).toBe("pastLetters");
  });

  it("leaves what cannot be seen out of a prefix", () => {
    expect(cleanPrefix("A\u202e-\u200b\n附 ")).toBe("A-附 ");
  });

  it("has no spaces at the ends of a label, which the page box would not find", () => {
    expect(labelPrefix("decimal", " \u3000Page ")).toBe("Page ");
    expect(labelPrefix("none", " Cover ")).toBe("Cover");
  });

  it("keeps the labelled pages selected", () => {
    expect(
      selectionAfter({ kind: "setPageLabels", first: 1, count: 2, style: "decimal", prefix: "", start: 1 }),
    ).toEqual({ pages: [1, 2], anchor: 1 });
    expect(selectionAfter({ kind: "removePageLabels" }).pages).toEqual([]);
  });
});

describe("PageLabelsDialog", () => {
  const dialog = (props: Partial<Parameters<typeof PageLabelsDialog>[0]> = {}) => {
    const all = {
      open: true,
      onOpenChange: vi.fn(),
      pageCount: 12,
      selectedPages: [0, 1, 3],
      hasLabels: false,
      onLabel: vi.fn(),
      onRemove: vi.fn(),
      ...props,
    };
    render(<PageLabelsDialog {...all} />);
    return all;
  };

  it("starts with the selected pages, shows what they become, and labels them", async () => {
    const user = userEvent.setup();
    const { onLabel, onOpenChange } = dialog();
    expect(screen.getByLabelText(t.first)).toHaveValue(1);
    expect(screen.getByLabelText(t.last)).toHaveValue(4);
    await user.selectOptions(screen.getByLabelText(t.style), "lowerRoman");
    await user.type(screen.getByLabelText(t.prefix), "P-");
    expect(screen.getByRole("status")).toHaveTextContent(t.preview(1, "P-i", 4, "P-iv"));
    await user.click(screen.getByRole("button", { name: t.confirm }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onLabel).toHaveBeenCalledWith({ first: 0, count: 4, style: "lowerRoman", prefix: "P-", start: 1 });
  });

  it("says what is wrong, at the field it is about, and applies nothing", async () => {
    const user = userEvent.setup();
    const { onLabel } = dialog();
    const last = screen.getByLabelText(t.last);
    await user.clear(last);
    await user.type(last, "13{Enter}");
    expect(screen.getByRole("alert")).toHaveTextContent(t.badRange(12));
    expect(last).toBeInvalid();
    expect(last).toHaveAccessibleDescription(t.badRange(12));
    expect(screen.getByRole("button", { name: t.confirm })).toBeDisabled();
    await user.clear(last);
    await user.type(last, "4");
    await user.clear(screen.getByLabelText(t.start));
    expect(screen.getByRole("alert")).toHaveTextContent(t.badStart(LIMITS.maxPageLabelStart));
    expect(onLabel).not.toHaveBeenCalled();
  });

  it("needs a prefix without a number, and no start", async () => {
    const user = userEvent.setup();
    const { onLabel } = dialog({ selectedPages: [2] });
    await user.clear(screen.getByLabelText(t.start));
    await user.selectOptions(screen.getByLabelText(t.style), "none");
    expect(screen.getByLabelText(t.start)).toBeDisabled();
    expect(screen.getByRole("alert")).toHaveTextContent(t.noPrefix);
    await user.type(screen.getByLabelText(t.prefix), "封面");
    expect(screen.getByRole("status")).toHaveTextContent(t.preview(3, "封面", 3, "封面"));
    await user.click(screen.getByRole("button", { name: t.confirm }));
    expect(onLabel).toHaveBeenCalledWith({ first: 2, count: 1, style: "none", prefix: "封面", start: 1 });
  });

  it("says at the numbering when letters do not go that far", async () => {
    const user = userEvent.setup();
    dialog({ pageCount: LAST_LETTERS + 1, selectedPages: [0, LAST_LETTERS] });
    await user.selectOptions(screen.getByLabelText(t.style), "lowerAlpha");
    expect(screen.getByLabelText(t.style)).toHaveAccessibleDescription(t.pastLetters(LAST_LETTERS));
    expect(screen.getByLabelText(t.prefix)).toBeValid();
  });

  it("removes the labels only of a document that has some", async () => {
    const user = userEvent.setup();
    const { onRemove } = dialog({ hasLabels: true });
    await user.click(screen.getByRole("button", { name: t.remove }));
    expect(onRemove).toHaveBeenCalledOnce();
  });

  it("has nothing to remove without labels", () => {
    dialog();
    expect(screen.getByRole("button", { name: t.remove })).toBeDisabled();
  });
});

describe("page labels in the thumbnails", () => {
  beforeEach(() => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  });

  const thumbnails = (editing: Partial<PageEditing>) => {
    const apply = vi.fn<PageEditing["apply"]>(() => Promise.resolve());
    render(
      <Thumbnails
        pages={[LETTER, LETTER, LETTER]}
        doc={1}
        currentPage={1}
        onJumpToPage={vi.fn()}
        editing={{ allowed: true, cropAllowed: true, apply, ...editing }}
        requestDelayMs={0}
      />,
    );
    return apply;
  };
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.pointer({ target: screen.getAllByRole("option")[1]!, keys: "[MouseRight]" });
    return screen.findByRole("menuitem", { name: new RegExp(strings.pages.pageLabels) });
  };

  it("labels the page chosen", async () => {
    const user = userEvent.setup();
    const apply = thumbnails({});
    await user.click(await openMenu(user));
    await user.click(await screen.findByRole("button", { name: t.confirm }));
    expect(apply).toHaveBeenCalledWith({
      kind: "setPageLabels",
      first: 1,
      count: 1,
      style: "decimal",
      prefix: "",
      start: 1,
    });
  });

  it("says when the labels the document has are damaged, and then lets them be removed", async () => {
    const user = userEvent.setup();
    const apply = vi.fn<PageEditing["apply"]>((edit) =>
      edit.kind === "setPageLabels" ? Promise.reject({ code: "corrupted", message: "" }) : Promise.resolve(),
    );
    thumbnails({ apply });
    await user.click(await openMenu(user));
    // Labels that cannot be read are shown as none.
    expect(await screen.findByRole("button", { name: t.remove })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: t.confirm }));
    expect(await screen.findByText(t.damaged)).toBeInTheDocument();
    await user.click(await openMenu(user));
    await user.click(await screen.findByRole("button", { name: t.remove }));
    expect(apply).toHaveBeenLastCalledWith({ kind: "removePageLabels" });
  });

  it("is not offered when the author does not allow changing the document", async () => {
    const user = userEvent.setup();
    thumbnails({ cropAllowed: false });
    expect(await openMenu(user)).toHaveAttribute("aria-disabled", "true");
  });
});
