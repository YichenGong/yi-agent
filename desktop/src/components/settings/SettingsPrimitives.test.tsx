/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import {
  SettingsBanner,
  SettingsEmptyState,
  SettingsPageContainer,
  SettingsRow,
  SettingsSection,
  SettingsSegmentedControl,
  SettingsSwitch,
} from "./SettingsPrimitives";
import { CloseIcon, SettingsTabIcon } from "./SettingsIcons";

afterEach(cleanup);

function elementsWithClass(container: HTMLElement, className: string) {
  return Array.from(container.querySelectorAll("*")).filter((el) =>
    (el.getAttribute("class") ?? "").split(/\s+/).includes(className),
  );
}

describe("SettingsPrimitives", () => {
  it("renders SettingsSection with data-settings-section and action slot", () => {
    const { container } = render(
      <SettingsPageContainer>
        <SettingsSection
          title="Appearance"
          description="Pick theme"
          dataSection="appearance"
          action={<button type="button">Reset</button>}
        >
          <SettingsRow label="Theme" description="Dark or light">
            <span>Control</span>
          </SettingsRow>
        </SettingsSection>
      </SettingsPageContainer>,
    );

    const section = container.querySelector('[data-settings-section="appearance"]');
    expect(section).toBeTruthy();
    expect(screen.getByText("Appearance")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reset" })).toBeTruthy();
    expect(screen.getByText("Theme")).toBeTruthy();
  });

  it("clips the SettingsSection card body so flush children cannot square off its corners", () => {
    // 卡片里的满宽子块（如 RemoteSettings 的 ServerForm）自带底色与边线；卡片不裁
    // 溢出的话，子块会把圆角「填成直角」，顶边也会和卡片描边叠成双线。
    const { container } = render(
      <SettingsSection title="Servers" dataSection="servers">
        <div>row</div>
      </SettingsSection>,
    );

    const body = container.querySelector('[data-settings-section] > div:nth-child(2)');
    const classes = (body?.getAttribute("class") ?? "").split(/\s+/);
    expect(classes).toEqual(
      expect.arrayContaining(["rounded-xl", "border", "border-line", "bg-surface/55", "overflow-hidden"]),
    );
  });

  it("toggles aria-pressed and invokes onChange in SettingsSegmentedControl", () => {
    const onChange = vi.fn();
    render(
      <SettingsSegmentedControl
        value="dark"
        onChange={onChange}
        options={[
          { value: "dark", label: "Dark" },
          { value: "light", label: "Light" },
        ]}
      />,
    );

    const darkBtn = screen.getByRole("button", { name: "Dark" });
    const lightBtn = screen.getByRole("button", { name: "Light" });
    expect(darkBtn.getAttribute("aria-pressed")).toBe("true");
    expect(lightBtn.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(lightBtn);
    expect(onChange).toHaveBeenCalledWith("light");
  });

  it("renders SettingsBanner with semantic tone and explicit role", () => {
    render(
      <>
        <SettingsBanner tone="danger" role="alert">
          Connection failed
        </SettingsBanner>
        <SettingsBanner tone="success" role="status">
          Saved
        </SettingsBanner>
      </>,
    );

    expect(screen.getByRole("alert").textContent).toContain("Connection failed");
    expect(screen.getByRole("status").textContent).toContain("Saved");
  });

  it("renders SettingsSwitch with role=switch and toggles state", () => {
    const onChange = vi.fn();
    render(<SettingsSwitch label="Enable server" checked={false} onChange={onChange} />);
    const sw = screen.getByRole("switch", { name: "Enable server" });
    expect(sw.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(sw);
    expect(onChange).toHaveBeenCalledWith(true);
  });

  it("does not fire onChange when SettingsSwitch is disabled", () => {
    const onChange = vi.fn();
    render(
      <SettingsSwitch label="Enable server" checked={false} disabled onChange={onChange} />,
    );
    const sw = screen.getByRole("switch", { name: "Enable server" }) as HTMLButtonElement;
    expect(sw.disabled).toBe(true);
    fireEvent.click(sw);
    expect(onChange).not.toHaveBeenCalled();
  });

  it("renders SettingsEmptyState and marks decorative icons aria-hidden", () => {
    const { container } = render(
      <>
        <SettingsEmptyState title="No devices" description="Generate a code to pair" />
        <SettingsTabIcon tabId="remote" />
        <CloseIcon />
      </>,
    );

    expect(screen.getByText("No devices")).toBeTruthy();
    const svgs = Array.from(container.querySelectorAll("svg"));
    expect(svgs.length).toBeGreaterThanOrEqual(2);
    for (const svg of svgs) {
      expect(svg.getAttribute("aria-hidden")).toBe("true");
    }
  });

  it("gives SettingsRow a @container ancestor for its @md variants", () => {
    const { container } = render(
      <SettingsRow label="Theme" description="Dark or light" className="extra-row-class">
        <span>Control</span>
      </SettingsRow>,
    );

    const containers = elementsWithClass(container, "@container");
    const responsive = elementsWithClass(container, "@md:flex-row");
    expect(containers).toHaveLength(1);
    expect(responsive).toHaveLength(1);

    const containerEl = containers[0];
    const responsiveEl = responsive[0];

    // The query container must be an ancestor, never the same node as the @md:* styles.
    expect(responsiveEl).not.toBe(containerEl);
    expect(containerEl.contains(responsiveEl)).toBe(true);
    expect(containerEl.getAttribute("class")?.split(/\s+/)).not.toContain("@md:flex-row");

    // The container element is the row's outer element and keeps the className passthrough.
    expect(container.firstElementChild).toBe(containerEl);
    expect(containerEl.getAttribute("class")?.split(/\s+/)).toContain("extra-row-class");

    // The plan's row class string is preserved verbatim on the inner element.
    const responsiveClasses = responsiveEl.getAttribute("class")?.split(/\s+/) ?? [];
    for (const cls of [
      "flex",
      "flex-col",
      "gap-2.5",
      "px-4",
      "py-3.5",
      "@md:flex-row",
      "@md:items-center",
      "@md:justify-between",
      "@md:gap-6",
    ]) {
      expect(responsiveClasses).toContain(cls);
    }
  });

  it("associates the SettingsRow label with its input via htmlFor", () => {
    render(
      <SettingsRow label="Theme" htmlFor="settings-theme-select">
        <select id="settings-theme-select" />
      </SettingsRow>,
    );

    const label = screen.getByText("Theme").closest("label");
    expect(label).toBeTruthy();
    expect(label?.getAttribute("for")).toBe("settings-theme-select");

    const select = document.getElementById("settings-theme-select");
    expect(select).toBeTruthy();
    // The label's control resolves to the row's input, and getByLabelText proves the association.
    expect((label as HTMLLabelElement).control).toBe(select);
    expect(screen.getByLabelText("Theme")).toBe(select);
  });

  it("renders SettingsRow label as a plain div when htmlFor is omitted", () => {
    render(
      <SettingsRow label="Theme">
        <span>Control</span>
      </SettingsRow>,
    );

    expect(screen.getByText("Theme").closest("label")).toBeNull();
  });
});
