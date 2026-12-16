// The sections of the internal pages. The sidebar reads these lists, so add an
// entry here when you add a section to a page.

export interface InternalSection {
  /** The id of the section element. The sidebar links to it. */
  id: string;
  title: string;
}

/** The sections of `/internal/design`. Each template lists its own tokens. */
export { DESIGN_SECTIONS } from "./design/sections";

/** One entry for each `Showcase` on `/internal/components`, in page order. */
export const COMPONENT_SECTIONS: InternalSection[] = [
  // Actions
  { id: "button", title: "Button" },
  { id: "button-group", title: "Button group" },
  { id: "toggle", title: "Toggle" },
  { id: "toggle-group", title: "Toggle group" },
  { id: "kbd", title: "Kbd" },
  // Text entry
  { id: "text-fields", title: "Input, Label, Textarea" },
  { id: "input-group", title: "Input group" },
  { id: "field", title: "Field" },
  { id: "input-otp", title: "Input OTP" },
  // Choices
  { id: "select", title: "Select" },
  { id: "native-select", title: "Native select" },
  { id: "combobox", title: "Combobox" },
  { id: "checkbox", title: "Checkbox" },
  { id: "radio-group", title: "Radio group" },
  { id: "switch", title: "Switch" },
  { id: "slider", title: "Slider" },
  { id: "calendar", title: "Calendar" },
  // Overlays
  { id: "dialog", title: "Dialog" },
  { id: "alert-dialog", title: "Alert dialog" },
  { id: "sheet", title: "Sheet" },
  { id: "drawer", title: "Drawer" },
  { id: "popover", title: "Popover" },
  { id: "hover-card", title: "Hover card" },
  { id: "tooltip", title: "Tooltip" },
  // Menus
  { id: "dropdown-menu", title: "Dropdown menu" },
  { id: "context-menu", title: "Context menu" },
  { id: "menubar", title: "Menubar" },
  { id: "command", title: "Command" },
  { id: "navigation-menu", title: "Navigation menu" },
  // Navigation
  { id: "breadcrumb", title: "Breadcrumb" },
  { id: "pagination", title: "Pagination" },
  { id: "tabs", title: "Tabs" },
  { id: "sidebar", title: "Sidebar" },
  // Data
  { id: "card", title: "Card" },
  { id: "table", title: "Table" },
  { id: "item", title: "Item" },
  { id: "avatar", title: "Avatar" },
  { id: "badge", title: "Badge" },
  { id: "carousel", title: "Carousel" },
  { id: "chart", title: "Chart" },
  // Feedback
  { id: "alert", title: "Alert" },
  { id: "toast", title: "Toast" },
  { id: "progress", title: "Progress" },
  { id: "spinner", title: "Spinner" },
  { id: "skeleton", title: "Skeleton" },
  { id: "empty", title: "Empty" },
  // Structure
  { id: "accordion", title: "Accordion" },
  { id: "collapsible", title: "Collapsible" },
  { id: "separator", title: "Separator" },
  { id: "scroll-area", title: "Scroll area" },
  { id: "resizable", title: "Resizable" },
  { id: "aspect-ratio", title: "Aspect ratio" },
];
