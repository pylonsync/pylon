# Template UI

Every template with a frontend uses the same component kit and builds its
screens from it. `test/scaffold.test.mjs` checks the parts a test can see.

## The kit

`templates/_ui` is copied over every template that has an `app/` folder, by
`bin/create-pylon.js` and by `dev.mjs`. It holds:

- `components/ui/*`: shadcn components on the ui-sdk base, style
  `ui-sdk-nova`, made with `npx shadcn add`. Do not edit them by hand.
- `components.json`, `hooks/use-mobile.ts`, `lib/utils.ts`.
- `app/internal/layout.tsx`, `app/internal/showcase.tsx`,
  `app/internal/sections.ts` and `app/internal/components/`: the gallery of
  every kit component.

A template does not ship any of these files. It ships its own
`app/internal/design/page.tsx` and `app/internal/design/sections.ts` (its
tokens), and its own `app/globals.css`.

To update the kit, run `npx shadcn add <names> --overwrite` in a scratch
shadcn project made with `npx shadcn init --base ui-sdk --preset nova`, then
copy `src/components/ui` into `templates/_ui/components/ui`. Then apply
these hand edits again:

- `button.tsx` and `badge.tsx`: the `destructive` variant is solid
  (`bg-destructive text-white`). The generated variant is red text on a red
  tint.
- `dialog.tsx` and `alert-dialog.tsx`: the content has
  `max-h-[calc(100dvh-2rem)]`, `overflow-y-auto` and
  `[overflow-wrap:anywhere]`, so a long form or a long unbroken name scrolls
  or wraps on a short screen and the buttons stay reachable.
- `input-group.tsx`: the group dims only when its input
  (`data-slot=input-group-control`) is disabled. The generated group dims
  when any child is disabled, such as a send button with no text.
- `dropdown-menu.tsx`: `DropdownMenuContent` is at least as wide as its
  trigger and grows to fit its items (`w-auto
  min-w-[max(8rem,var(--anchor-width))]`). The generated menu is exactly the
  trigger's width, so a menu from an icon button wraps every item.
- `sheet.tsx`: a left or right sheet gets `w-3/4 sm:max-w-sm` as plain
  classes, so a caller's `className="w-full sm:max-w-md"` replaces them.
  The generated classes carry a `data-[side=…]:` prefix that outranks a plain
  class.
  The sheet scrolls (`overflow-y-auto`) when its content is taller than the
  screen, and a top or bottom sheet stops at `90dvh`. Do not add a scroll
  class to a `SheetContent`.
- `sidebar.tsx`: the desktop sidebar container is `inert` while it is
  collapsed off screen, so its controls leave the tab order.
- `toast.tsx`: `ToastDescription` has `select-text`, so a user can copy a
  link or code from a toast. The title and description wrap long unbroken
  text. The title shows at most 3 lines and the description 4, so a long value cannot
  cover a phone screen.
- `sidebar.tsx`: `SidebarMenuSkeleton` takes its width from `useId`. The
  generated one uses `Math.random()`, so server and client render
  different widths.

## A template's dependencies

`@ui-sdk/react` and `@ui-sdk/core` (same version), `cn`,
`class-variance-authority`, `lucide-react`, `recharts`, `tw-animate-css`, and
`shadcn` as a dev dependency. No `clsx`, `tailwind-merge`, Radix or other
component library.

## A template's `globals.css`

- `@layer ui-sdk;` first, then `tailwindcss`, `tw-animate-css` and
  `shadcn/tailwind.css`.
- Every shadcn token: the base colors, `--chart-1` to `--chart-5` and the
  `--sidebar-*` set, in `:root` and `.dark`, each mapped in `@theme inline`.
- `tsconfig.json` uses `"jsx": "react-jsx"`.

## Screens

- A page file (`app/**/page.tsx`) loads data and composes components. The
  components live in `components/`, take props and hold no `db` calls, so a
  test renders them from fixtures.
- Keep a component to one job. Split one past about 200 lines.
- Use a kit component wherever one exists. Do not hand-write a button, a
  modal, a menu, tabs, a select, a tooltip or a sidebar.

Which component for which job:

| Job | Component |
|---|---|
| Create or edit a record with up to about 6 fields | `Dialog` with a form component inside |
| Edit a record next to a list, or a longer form | `Sheet` (side `right`) |
| An action sheet on a phone | `Drawer` |
| Confirm a delete or another action that cannot be undone | `AlertDialog`, never `window.confirm` |
| Actions on a row or a card | `DropdownMenu` on a `Button` with `size="icon"` |
| Switch between panels of one page, or filter a list with counts | `Tabs` |
| Pick one of a few options in a form | `Select`, `RadioGroup` or `ToggleGroup` |
| Search across the app | `CommandDialog` on ⌘K |
| A form field | `Field`, `FieldLabel`, `FieldDescription`, `FieldError` in a `FieldGroup` |
| A result after an action | `toast` |
| Nothing to show | `Empty` |
| Loading | `Skeleton` in the shape of the content |
| App navigation | `SidebarProvider`, `Sidebar`, `SidebarInset`, `SidebarTrigger` |

A form stays on the page only when the form is the page:

- sign-in and sign-up,
- a public lead form on a marketing page (waitlist, contact, booking),
- a chat or comment composer,
- a search or filter input.

## ui-sdk differences from Radix shadcn

- A trigger takes `render`, not `asChild`: `<DialogTrigger render={<Button />}>`.
- A menu item runs `onSelect`. A `DropdownMenuLabel` goes inside a
  `DropdownMenuGroup`.
- `Select` takes `items` (value to label) so the trigger shows the label, and
  `value={null}` for no choice.
- A `DropdownMenuRadioItem` keeps the menu open. Pass `closeOnSelect` to
  close it on a choice.
- `Card` has no `render` prop. Wrap it in a `<section>` when it needs to be a
  landmark.
- `ButtonGroup` rounds only its outer corners and has no pill shape. For a
  round stepper, use a `div` with ghost icon `Button`s.
- An `Input type="url"` rejects a site-relative path such as
  `/api/files/…`. Use `type="text"` with `inputMode="url"` for a field that
  can hold one.
- Do not put a popup (`Popover`, `Select`, a menu) inside a `<p>`: its
  content renders a `<div>`, which is a hydration error inside a `<p>`.
- `AlertDialogAction` does not close the dialog. Control `open`, and close it
  when the async action finishes.
- `Command` filters by itself. With your own search, pass `filter={false}`
  with `query` and `onQueryChange`, and `autoHighlight` so Enter runs the
  first result.
- Mount `Toaster` once, in the app shell, and call `toast(title, { description })`.
- In a test, find the command input with `getByRole("combobox")`: the result
  list has the same label.
- `useAuth().isLoaded` is false during server rendering and until the
  server answers. An auth gate shows a loading state until then.
