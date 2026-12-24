/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { render, screen, cleanup } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import { HomeHero } from "./HomeHero";

afterEach(cleanup);

describe("HomeHero", () => {
  it("renders the localized English headline", () => {
    render(
      <I18nProvider language="en">
        <HomeHero />
      </I18nProvider>,
    );
    const hero = screen.getByTestId("home-hero");
    expect(hero.querySelector("h1")?.textContent).toBe("Build your future.");
  });

  it("renders the localized Chinese headline", () => {
    render(
      <I18nProvider language="zh-CN">
        <HomeHero />
      </I18nProvider>,
    );
    const hero = screen.getByTestId("home-hero");
    expect(hero.querySelector("h1")?.textContent).toBe("开始构建你的想法");
  });

  it("uses mt-auto so home empty layout centers without clipping top overflow", () => {
    const { container } = render(<HomeHero />);
    const root = container.firstElementChild as HTMLElement;
    expect(root.className.split(/\s+/)).toContain("mt-auto");
  });
});
