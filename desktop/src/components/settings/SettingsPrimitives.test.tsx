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
});
