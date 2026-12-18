# Backmux HTML player specification

**Scope** • Format 6 recordings, the standalone libth HTML exporter, Backmux Record Manager, offline playback, embedding and the optional live client.

The exported HTML is the product. Every included view and its built-in controls must work when someone downloads the file, disconnects the network and opens it in a browser. No host script is required for ordinary use. A host may direct the same player through its public interface.

This document describes the shipped interface. **Acceptance** means a behavior to test. **Limit** identifies a boundary or an incomplete behavior. [SPEC.md](SPEC.md) governs the bytes on disk and on the wire, especially A37–A39. This document does not change that format.

## 1. Units and ownership

| Quantity | Convention |
| --- | --- |
| Time in JavaScript | Seconds. Recording time is independent of presentation time. |
| Native recording clock | Integer nanoseconds relative to the recording origin for time calculations. C export ranges use the native recording timestamps. |
| Beat | 16 per second, 62.5 ms each. A slice contains 240 beats or 15 seconds. A full chunk covers 16 slices or 240 seconds. |
| Cell | Column first, row second. Indices start at zero. Cell centers add 0.5 to each coordinate. |
| Chapter | Zero-based API index. A blank label displays a one-based chapter number. |
| Geometry | Degrees for all angles, inches for panel diagonals, millimeters for radius and stand height. |
| Zoom | Each unit doubles magnification. −1 is 0.5×, 0 is 1×, 1 is 2× and 2 is 4×. |
| Playback rate | Signed multiplier. Zero pauses, negative goes backward. |

The recorder decides what happened and which writes are one observable update. The decoder reconstructs those states. The player controls when and where to show them. The viewer can inspect history without changing the recording. Presentation cues and hardware bindings belong to a player instance.

## 2. Build and export

### Backmux

Press **Ctrl-Space**, then **r** to open Record Manager. Select a recording, press **x** and mark the range. The whole run starts selected. Space changes the endpoint under adjustment, Left and Right move it finely, Up and Down move by a block. A press or drag on the timeline moves the nearer endpoint.

| Context | Input | Result |
| --- | --- | --- |
| Clip selection | Enter | Continue to single-clip format selection. |
| Clip selection | a / l / c | Add this range / open the list / add the latest full-mux capture. |
| HTML Chapters | Up or Down | Select a chapter. |
| HTML Chapters | r, edit, Enter | Set its label. Escape cancels the edit. Clear the label to restore numbering. |
| HTML Chapters | + / − / Delete | Move later / earlier / remove the selected entry. |
| HTML Chapters | a | Return to the records list. Select a source, then x and a again. |
| HTML Chapters | c / Enter / Escape | Add the latest mux capture / open HTML Save Export / return to the range. |
| Save Export | Tab or Shift-Tab, Space, Enter | Navigate fields, toggle a choice, submit. Escape returns one step. |

The chapter queue holds up to 32 entries in Backmux. It can mix runs, ranges and mux recordings. An empty filename shows the extension as a hint. The user supplies a name. Save Export accepts a destination or an absolute filename. The compact dialog hides advanced choices. Use at least 54 columns and 20 available rows for the full HTML dialog.

In Save Export, choose the displays and optional features under **Include with terminal**. **CRT view** sets the initial view. **Display controls** makes the view selector available when more than one display ships. **Pointer** packs recorded mouse playback. Keep **Live client** off for ordinary recordings.

With the default prefix, Ctrl-Space R cycles mux capture through screen only, screen with effects, and off. Both capture modes request unpressed motion across the mux. Each pane still receives only the mouse reports its program requested. A pane recording alone can lack motion between clicks. To include the full mux, press **c** in Clip Selection, then **Enter** on the chapter list. Effects are opt-in and become part of captured frames. Export cannot subsequently remove them.

```sh
backmux manager export NAME html small.html --views terminal --no-filter --no-pointer
backmux manager export NAME html all.html --views all --no-crt --loop
backmux manager export NAME html cuts.html --views all \
  --clip RECORD_ID 1 0 12 "First run" --screen mux.th5 "Console" \
  --clip OTHER_ID 2 "" "" "Second run"
```

NAME is a valid manager target. Once chapter arguments are present, they supply the entire ordered list. Use exact record IDs. FROM and TO are elapsed seconds, or both empty for the whole run. An existing output is refused. A failed export must leave the previous file intact.

### libth

```sh
th export first.th5 --chapter "Opening" --clip second.th5 --chapter "Details" \
  --views terminal,studio,lcd --no-crt --autoplay --loop -o player.html
```

Each `--chapter` names the most recent input. Each `--clip PATH` appends another screen recording. Sibling `.thst` archives supply reflowable text when available. `--thst` overrides the first archive. `--fragment` emits an embeddable section. `--presentation FILE` embeds a JSON cue sheet. HTML and a runnable native binary are separate export targets.

Rust callers use `Recording::export_chapter` with `(index, count, name)`. C callers use `th_play_export_chapter_fd` from [include/th_rec.h](include/th_rec.h). Write in increasing order to the same output, using identical theme and player options. Each call borrows its source handles for that call. Discard partial output on failure. The first call writes the shell and the last adds scripts. The one-clip entry points remain valid.

### What travels in the file

| View mask | Name | Display |
| ---: | --- | --- |
| 1 | terminal | Plain viewport |
| 2 | classic | Desktop 4:3 tube |
| 4 | studio | Professional 4:3 tube |
| 8 | wide | InterView-inspired 16:9 tube |
| 16 | lcd | Parametric flat or curved panel |
| 31 | all | All five |

Combine bits or pass comma-separated view names. Zero selects Terminal and Classic, or Terminal and Wide with a 16:9 aspect request. Explicit aspect requests require the corresponding CRT in the CLI. Use the LCD preset for LCD shape. A terminal-only build omits the CRT renderer and LCD. CRT cases share one renderer. LCD presets share one housing generator.

| Control mask | Visible feature |
| ---: | --- |
| 1 | Play, chapter picker when needed, search when packed, fullscreen if supported |
| 2 | Scrub bar |
| 4 | Speed |
| 8 | Jog |
| 16 | Logical font size |
| 32 | Clock |
| 64 | Display and camera settings |
| 127 | All seven groups |

Backmux accepts `--controls all`, `none`, a value from 0 to 127, or comma-separated `playback,scrub,speed,jog,font-size,time,crt`. Hiding controls changes the UI. Select modules separately to reduce bytes.

* Search defaults on. `--no-filter` removes the browser search worker and UI implementation.
* Recorded pointer defaults on. `--no-pointer` removes spline reconstruction and the overlay. The reader still consumes mouse records.
* Live input defaults off. `--stream` includes the encoder and live client. C controls flags 128 and 256 select live input and omit the pointer respectively.
* The recording stores one set of playback options, theme and scripts. Each clip retains its origin, range, widths, mode metadata, chunks and optional logical archive. The HTML carries data as JSON and base64. Names must round-trip as text, including quotes, markup and closing script tags.
* The build packs independent modules once. Export concatenates selected frames. The same browser decoder reads the modules and recording. Excluding a module from an HTML export does not remove its packed bytes from an exporter executable that can offer it.

## 3. Timeline and transport

For chapter i, duration is `max(0, to[i] - from[i])`. Its start is the sum of all preceding durations. Local time equals `from[i] + elapsed - start[i]`. The clock, scrub bar, loop, jog and API seek address the whole list. The following chapter owns a shared boundary. The final endpoint reaches the last frame. The player keeps at most two decoded chapter sources in its segment cache.

A chapter change resets the prior clip's search and history context, selects the new source, updates the menu and emits `th:chapter`. Moving backward crosses the same boundaries. The chapter menu jumps to a chapter start. The speed and playing state survive a chapter jump. Loop applies at the ends of the entire list. Clips can have different dimensions, palettes of cell colors, mouse modes and logical histories.

| Control | Behavior |
| --- | --- |
| Mint play/pause button or focused Space | Pause or resume. A zero rate resumes at 1×. Starting forward at the end restarts at the beginning. Reverse at the beginning starts from the end. |
| Left or Right in player focus | Pause and move one beat backward or forward. |
| Scrub | Seek on the global timeline. Zero-length recordings disable transport. |
| Speed | Set signed rate. A custom jog rate appears in the selector. |
| Jog | Drag left for reverse or right for forward. Nonzero jog starts playback. Center stops. |
| Time | Elapsed and total. Below 0.01× the clock exposes sub-beat progress to six decimal places. |
| Find / f | Find toggles search. The f key opens it during playback. |
| Display / zoom | Choose a view. The magnifier doubles the default scale or resets the zoom and its offset. |
| Settings / fullscreen | Open settings or toggle browser fullscreen when supported. Escape dismisses settings. |

The logarithmic jog slider has normalized position x from −1 to +1. Let p be its absolute value. Multiply the following magnitude by the sign of x.

| Interval | Magnitude |
| --- | --- |
| p < 0.012 | 0 |
| 0.012 through 0.05 | 0.0001 |
| 0.05 to 0.44 | 10 raised to `4 × (p − 0.44) / 0.39` |
| 0.44 through 0.56 | 1 |
| 0.56 through 1 | 10 raised to `2 × (p − 0.56) / 0.44` |

The inverse mapping places 1× at ±0.5 and minimum speed at ±0.03. Each normal-speed plateau covers 12% of its half-track. Frame scheduling limits one clock step to 250 ms of wall time. Slow rendering can therefore slow playback. Browser scheduling cannot promise every intermediate image will reach a physical screen at high rates.

## 4. Recorded image, pointer and history

### Screen state

Preserve alternate buffers, glyphs, colors, attributes, links, cursor state, erasures, scroll rectangles, resizes and recorded ordering. Spatial cells stay in their recorded grid. In the terminal view, fit the columns to the width when primary history includes a full-width scroll from row zero and mouse reporting is off. Show the bottom rows first. Click the grid and scroll up to read the upper rows and earlier history. Search and monitor views keep the full grid visible. Logical text can reflow within the selected font or Fit width. Camera zoom must not silently rewrite a spatial recording. Logical font settings only apply to logical data.

Ungrouped observable moves can appear progressively within a beat. A synchronized redraw uses `begin_change` and `try_end_change` in the recorder. Its `OP_ONE` group must appear together, including in reverse. Do not simulate row selection by typing replacement text. Change the style of the selected cells in one redraw. Pointer events remain outside that group.

### Mouse

The program's request for mouse reporting and the presence of recorded motion are independent signals. Read the per-frame BM6T flags first and use clip defaults for older recordings. An idle pointer does not imply the program surrendered mouse ownership.

* A38 encodes one event list per active beat. Suppress only redundant consecutive motion with unchanged position, held state and modifiers. Preserve every discrete action, wheel tick, changed modifier and intermediate path cell. Empty beats emit no mouse moves.
* The payload before compression costs `varint_bytes(N) + 2N + 2E` bytes, excluding the opcode. N is 1–4096 events and E is the number of escaped axes. The control column precedes packed X then Y ZigZag nibbles. Code 15 escapes to a little-endian absolute 16-bit coordinate. Keyframes restore validity, cell, held mask and modifiers.
* For event i of N, use `beatStart + i × 0.0625 / N` seconds. The timing tradeoff is deliberate. Cell coordinates and ordering are retained. An exact physical timestamp within the beat cannot be recovered. Several actions can occupy one beat.
* The reference reader and native API use A38 cell centers and monotone cubic Hermite interpolation. The HTML pointer uses Catmull–Rom interpolation in recording time. It estimates a position inside each motion cell to smooth out the steps on a diagonal. Every recorded cell remains on the path at its assigned time.
* A press, release or wheel tick pins the pointer to the center of its cell with zero velocity. Gaps longer than 125 ms hold the previous position. A press changes the held mask until release, including across idle beats. The ring lasts 0.24 seconds of recording time. Reverse playback and seeks evaluate the same curve.
* The player draws the pointer separately. A pointer move alone does not redraw the curved LCD texture. The path estimates motion between recorded samples. It cannot recover the exact path or timing of a physical mouse.
* The recorded pointer is optional and distinct from the viewer's cursor. Hide it during search, logical text presentation, live attachment, out-of-bounds samples and power-off. The Settings checkbox becomes available after valid recorded mouse data. Disabling the overlay does not erase events.
* Projection uses content padding, content rotation, surface curvature and the screen transform. Inverse projection returns the cell for regional search, wheel and live input. Never treat a housing click as a terminal cell.

### Scrollback and search

Reconstruct history only through the current playback cut. Respect active screen, resize and region identity, including adjacent rectangles with overlapping row numbers. Click inside a region with available history to give it the wheel. Each wheel event moves three rows. Clicking another region changes the target. Clicking outside a region restores zoom. A drag on the case does not select a region. Preserve an anchor while its referenced row remains available. Do not draw a history track outside a CRT.

With mouse reporting, target the smallest matching active region and keep neighboring panels, headers and prompts stationary. Without it, order available rows as terminal history. A full-width scroll starting at row zero moves the entire terminal, including a prompt below the scrolling area. A single full-width region starting below row zero retains its vertical bounds. History cannot recover discarded or unmatched rows.

Search works in the active chapter. Use f in playback, Ctrl-Space F in a live Backmux pane with the default prefix, or right-click a recorded region to restrict the search. An occurrence carries a recording location. Enter seeks to the matching change and pauses. Press f to revisit results.

| Input | Search action |
| --- | --- |
| Text and Space | Extend a phrase. Fold case, repeated whitespace and punctuation. Browser and native Unicode punctuation sets differ. |
| Insert or click a result | Hide rows similar to this example. Multiple examples accumulate. |
| Delete or Ctrl-Z | Undo the latest exclusion first. |
| Backspace | Remove one query character. When empty, undo the latest exclusion. |
| Ctrl-R | Reset query and exclusions. |
| Arrows, wheel, Page Up/Down, Home/End | Navigate within results. |
| Ctrl-G, number, Enter | Go to a numbered result. |
| Ctrl-L / Ctrl-W / Ctrl-Y | Toggle numbers, wrapping or source. |
| Ctrl-T / Ctrl-U | Change timestamp display or time basis. |
| Ctrl-C | Close search. Browser selection retains normal copy behavior. Escape may also leave browser fullscreen. |
| Native Ctrl-H / Ctrl-F | Show search keys / return to whole-recording scope. |

The browser worker reads compressed clip data independently and discards stale generations. Browser filtering is JavaScript. The native search implementation is Rust. A WASM build of the library does not imply a WASM search module is included in an export.

## 5. Display geometry

The renderer owns one terminal grid. An LCD projects its canvas onto the panel. A CRT samples the same canvas through its shader. Switching views keeps the playback clock, selection of chapter, history and search state. Letterboxing preserves cell proportions. Spatial recordings never rewrap just to fill a monitor.

### Tubes

Coordinates are relative to a 1,000-unit front width. The glass dimensions determine the aspect ratio. The face includes the controls and pedestal.

| Case | Front height | Depth | Glass x, y, width, height | Shape |
| --- | ---: | ---: | --- | --- |
| `classic` | 886 | 890 | 80, 68, 840, 630 | 4:3 desktop, stepped rear housing |
| `studio` | 875 | 915 | 68, 52, 864, 648 | 4:3 equipment monitor, separate feet |
| `wide` | 748 | 673 | 52, 68, 896, 504 | 16:9 InterView-style workstation display |

A tube reserves 7% of the aperture width and 9% of its height for the safe area around the picture before fitting the grid. The molded lip, black glass border and physical case are separate. Cases carry no brand names. `fit-browser` removes the physical case. A custom SVG can supply a different aperture.

The case, ribs, ventilation and glass share a perspective transform. Cross-sections specify depth, top, bottom, corner radius and half-width. Connect corresponding vertices to close the top, bottom, back slopes and plinth. Reuse one drawing for the ventilation on either side. The visible face of the side approaches zero projected width as the viewing ray becomes tangent. The glass remains interactive. Angle is limited to ±42° and pitch to ±12°. Dragging changes the view around a fixed point. The lens keeps the same scale through the drag.

Classic tilts on a separate base. Its mechanical stops are −4° and +8°. The camera supplies the remaining pitch. Wide and Studio stay rigid. Wide uses a smaller camera rise. In all three, the camera approaches desk height without crossing it. The same projection places the contact shadow and each lower support edge. A scene duration applies to pitch as well as swivel and zoom.

CRT Auto (`view:'auto'`) chooses Wide above the geometric midpoint `sqrt(64/27)` of 4:3 and 16:9 when included. Otherwise it uses the first available 4:3 case, falling back to the available case. The selector offers Auto with multiple cases. A grid change may cause a cut. CRTs do not rotate into portrait.

WebGL implements the full signal model. The 2D fallback retains the image, glass, scanlines, case and power state. It cannot simulate the full phosphor and signal model.

| Settings slider | Range |
| --- | --- |
| Phosphor afterglow | 0–0.60 |
| Phosphor bloom | 0–0.45 |
| Tube curvature | 0–0.22 |
| Monitor bezel | 0–1 |
| Scanlines | 0–0.65 |
| Analog / chroma | 0–0.80 |

Profiles are `modern`, `classic`, `ibm-3278`, `ibm-3279`, `green`, `amber`, `white`, `rgb-15khz`, `composite`, `rf`, `vga` and `svga`. Modern disables tube processing. [crt_profiles.js](web/crt_profiles.js) defines the parameter defaults and slider mappings.

### Flat and curved panels

One housing serves all presets. The numbers are nominal panel geometry. These are stylized, unlabeled cases. No commercial CAD model or external asset is used.

| Preset | Diagonal | Aspect | Radius in mm | Physical pivot |
| --- | ---: | --- | ---: | --- |
| `ark` | 55″ | 16:9 | 1000 | Yes |
| `desktop` | 27″ | 16:9 | 0 | Yes |
| `gaming` | 32″ | 16:9 | 1500 | Yes |
| `panorama` | 49″ | 32:9 | 1000 | No |
| `oled` | 49″ | 32:9 | 1800 | No |
| `cinema` | 57″ | 32:9 | 1000 | No |
| `wide34` | 34″ | 21:9 | 1800 | No |
| `wide45` | 45″ | 21:9 | 800 | No |
| `dual` | 28″ | 16:18 | 0 | No |
| `standard` | 21″ | 4:3 | 0 | No |

For diagonal D inches and aspect X:Y, the unbent width W in mm equals `25.4 × D × X / hypot(X,Y)`. The half-angle at radius R is `W/(2R)` radians. The width across the chord is `2R sin(W/(2R))`. Radius zero takes the flat limit. The screen and pointer project from the same cylinder. For each output column the inverse mapping intersects the eye ray with that cylinder. Cache this mapping until the surface changes.

| Scene field | Values | Effect |
| --- | --- | --- |
| `preset` | Table above | Load the matching shape and radius, reset both rotations before overrides. |
| `mode` | `manual`, `auto`, `transition` | Choose who adjusts the panel when the grid changes. |
| `radius` | 0 or 800–3800 mm | Flat or curved. The slider advances in 50 mm steps. |
| `height` | 25–400 mm | Rail extension. One millimeter maps through the current display scale. |
| `tilt`, `angle` | ±20°, ±42° | Vertical pitch and horizontal swivel around the rear mount. |
| `pivot` | ±90° | Rotate the panel about its normal. Fixed stands clamp to zero. |
| `content` | −90°, 0°, +90° on the slider | Rotate the signal within the panel. Intermediate script angles can crop corners. |
| `power` | 0–1 | Display brightness multiplier. Playback continues independently. |
| `zoom` | −1 to 2 | Magnify the entire scene by `2 ** zoom`. Preserves panel shape, tilt, rotation and height. |
| `duration` | Seconds | Interpolate numeric values. Zero applies immediately. |
| `reveal` | Boolean | Request a pullback on entry to landscape Transition mode. |

**Manual** keeps the chosen preset and pose. Adjusting height translates the panel. The foot stays in place and the display scale is unchanged. Pitch does not extend the rail. At extreme manual heights or magnification a panel can leave the viewport. A new preset or viewport sets the framing. Manual rotation keeps the scale fixed, so raise the panel for clearance or zoom out for room before rotating.

**Auto** selects `ark` at +90° with −90° signal rotation below a grid ratio of 0.68. Otherwise minimize the absolute log ratio error among `desktop`, `wide34`, `panorama`, `dual` and `standard`. The ratio is columns times the measured cell width-to-height ratio divided by rows.

**Transition** is the initial LCD mode. Only 16:9 stands offer it. Entering from Terminal on a landscape grid can start with borderless flat content and pull back over 1.25 seconds. A portrait grid below 1 changes the signal to −90°, raises the display to 170 mm in the first 24% of a 1.45-second move, then pivots to +90°. Returning to landscape reverses the order, finishing at 80 mm. The signal changes before the physical move. Reduced-motion preference skips LCD tweens. There is no rotation message, volume control, or floating tutorial.

### Pointer interaction

The nearest edge in the outer 10% of the panel owns an edge drag. Invert the perspective and curvature at the point of contact. After a three-pixel threshold, lock the gesture until release. Pointer capture keeps the gesture attached when the cursor leaves the bezel.

| Action | Result |
| --- | --- |
| Drag along any of four edges | Pivot on supported stands. Angular displacement is measured about the panel center. |
| Drag across a visible left or right edge | Swivel only. |
| Drag across a visible top or bottom edge | Pitch only. |
| Drag the middle or stand vertically | Adjust the height alone. |
| Two-finger pinch on the LCD | Adjust zoom. Doubling the finger separation doubles magnification around the initial midpoint. |
| Wheel | Zoom around the pointer. A click in available history assigns the wheel to that region until another click or the end of that region. |
| Zoom slider | Magnify around the center of the viewport. Reset view restores 1× and zeroes pitch and swivel. |
| Drag a dial | Right or up increases its setting. Arrow keys adjust it by 0.05. |

Manual geometry gestures select Manual mode. Search and live input take precedence over panel drags. A physical key owns its press even near the edge. Only the cap and its marking recede. The socket and hit area stay fixed. Keyboard focus follows the rounded socket. Enter and Space activate focused keys once per press.

### Physical controls

These IDs also identify events and script bindings. Each control has a default action.

| Case | Controls in order | Default |
| --- | --- | --- |
| Classic | `previous`, `next`, `dimmer`, `brighter`, `power` | Navigate, change brightness by 0.1, switch tube power. |
| Wide | `previous`, `dimmer`, `brighter`, `next`, `power` | Same actions on the plinth. |
| Studio | `previous`, `play`, `next`, `fit`, `reset` | Navigate, play/pause, toggle zoom, reload the active profile. |
| Studio dials | `brightness`, `contrast`, `saturation`, `vsyncDrift` | First three range from 0 to 2. Vertical drift ranges from 0 to 1. |
| Studio switch | `power` | Switch tube power. |
| LCD lower rail | `pivot`, `power` | Toggle the physical pivot on 16:9 stands. Other stands rotate the content. Switch panel power. |

With multiple chapters, navigation requests the adjacent chapter. An invalid index leaves the chapter unchanged. With one chapter the same buttons move five seconds and preserve playback state. Tube power fades over 0.36 seconds and panel power over 0.35 seconds. A power change must leave the controls available.

## 6. Embedding and JavaScript

The standalone file works locally. A host may include an HTML fragment during parsing or use an iframe. An iframe needs `allowfullscreen` for fullscreen. Access to its JavaScript follows the browser's same-origin rules. There is no implicit cross-origin command channel. A restrictive content security policy must permit the inline player scripts and styles, dynamic module loading and blob workers for search.

```html
<iframe src="regions.html" title="Terminal session" width="960" height="720" allowfullscreen></iframe>
```

Within a player document, use `THPlayer.first()`, `THPlayer.players` or the `thPlayer` property of a `[data-th-recording]` section. `THPlayer.onReady(fn)` supplies the first controller. Each section emits a bubbling `th:ready` with its controller as detail when registered. Use the section reference for multiple instances. Register listeners before startup cues when their timing matters.

### Controller contract

| Member | Behavior |
| --- | --- |
| `element` | Owning section. |
| `getState()` | Snapshot of transport and display state. |
| `getChapters()` | Array of `{name,start,end}` in global seconds. |
| `goToChapter(i)` | Load the requested chapter. Returns false for an invalid index or a live session. |
| `play()`, `pause()` | Start or stop the recording clock. |
| `seek(seconds)` | Pause, clamp to the timeline and render. |
| `setLoop(bool)` | Change playback looping. |
| `setSpeed(rate)`, `setJog(rate)` | Set the rate or drive the transport, including reverse and pause. |
| `cellAt(clientX,clientY)` | Map browser client coordinates to `{col,row}`. Return null outside the image grid. |
| `getRowText(row)` | Return the visible playback row after history composition, with trailing whitespace removed. Out-of-range rows return null. Search UI text is excluded. |
| `getRegions()` | Spatial history rectangles with inclusive `top,bottom,left,right`, region `id`, available row `count` and current `up` offset. Returns an empty list when unavailable. |
| `scrollAt(col,row,rows)` | Move through history at this cell. Positive integer rows go back. Negative rows move toward the recorded position. Returns whether the view moved. |
| `getPointer()` | Last displayed sample or null. Includes validity, interpolated x and y, integer col and row, held mask, modifiers and last discrete event age when available. |
| `showPointer(bool)` | Toggle recorded pointer rendering when packed. |
| `getViews()` | Included view IDs. CRT Auto is derived from available cases. |
| `setScene(options)` | Set view, panel, pose or camera. Reject unknown views and LCD presets. An omitted view adjusts the current scene. |
| `getProfiles()`, `getAspectModes()` | Discover profile and aspect choices. Check included views before switching. |
| `setCrt(bool)`, `setProfile(id, overrides, seconds)` | Toggle the tube or apply a profile. |
| `setParams(patch, seconds)` | Adjust a subset of CRT parameters. |
| `setPhosphor(persistence,bloom,seconds)` | Adjust afterglow and bloom. |
| `setCurve(x,y,seconds)`, `setBezel(value,seconds)` | CRT curvature and shader bezel. Use `radius` for LCD curvature. |
| `setAspect(mode)`, `setMonitorBody(bool)` | Select an available CRT aspect or toggle the external case. |
| `setMonitorSvg(idOrFamily,spec)` | Register trusted SVG artwork and refresh the case. |
| `bind(id, fn)` | Intercept the physical control, call fn with its detail and return an unsubscribe function. |
| `orchestrate(spec)`, `takeControl()` | Start a presentation or stop further cues. |
| `attachStream(options)` | Optional live client. |

State includes `playing`, `elapsed`, `duration`, `chapter`, `speed`, `loop`, `orchestrating`, `streaming`, `view`, `angle`, `tilt`, `zoom`, `crt`, `profile`, `aspect`, `monitorBody` and `crtParams`. An active `lcd` adds the pose, preset, available presets, mode and power. Test for optional functions before calling them.

CRT patch names are grouped below. Use the current profile as the baseline.

* `enabled`, `power`, `persistence`, `excitation`, `decayR`, `decayG`, `decayB`, `bloom`, `scanlines`
* `curvatureX`, `curvatureY`, `cornerRadius`, `vignette`, `bezel`, `bezelR`, `bezelG`, `bezelB`
* `brightness`, `contrast`, `saturation`, `monochrome`, `tintR`, `tintG`, `tintB`
* `chromaBleed`, `noise`, `hsyncJitter`, `vsyncDrift`, `chromaticAberration`, `convergenceX`, `convergenceY`
* `maskType` (0 off, 1 grille, 2 shadow, 3 slot), `maskStrength`, `flicker`, `refreshSweep`, `burnIn`, `glassReflection`

Custom artwork accepts `{viewBox:[x,y,w,h],screen:[x,y,w,h],svg}` or a `render({profile,powered,prefix})` callback returning SVG markup. The artwork supplies a face without the built-in side. The registry resolves profile, family, then default. Pass null to clear an entry. This interface inserts trusted markup directly. Never interpolate recording text or untrusted chapter names into it.

### Events and remapping

The section emits `th:chapter` with `{index,name,start,end}` and a cancelable `th:control` with `{id}` or `{id,value}`. Both bubble. An observer can use `addEventListener` without suppressing the default. Calling `preventDefault()` or using `bind` takes ownership.

```js
const p = THPlayer.first()
p.setScene({view:'studio', angle:-18, tilt:3})
const restorePower = p.bind('power', () => {
  p.goToChapter((p.getState().chapter + 1) % p.getChapters().length)
})
const restoreDial = p.bind('contrast', ({value}) => p.setJog(value - 1))
// Restore both physical defaults when finished.
function releaseControls() {
  restorePower()
  restoreDial()
}
```

## 7. Presentation clock

Pass JSON through `--presentation` or an object to `orchestrate`. One controller operates the same player used for ordinary playback. No recording bytes are rewritten. A cue uses `at` in presentation seconds and an `action`. Negative cue times clamp to zero. Equal times retain declaration order. Seeking or reversing the recording does not rewind the presentation clock.

```json
{
  "autoplay": false,
  "controlVisibility": "on-complete",
  "actions": [
    {"at":0, "action":"chapter", "index":0},
    {"at":0, "action":"scene", "view":"lcd", "preset":"ark", "mode":"transition", "reveal":true},
    {"at":0, "action":"play"},
    {"at":2, "action":"scene", "mode":"manual", "angle":-24, "height":140, "duration":0.8},
    {"at":3, "action":"handoff"}
  ]
}
```

Time-zero cues run immediately. Set `autoplay:false` when a cue should decide whether playback starts. The default starts playback after processing those cues. Pausing the recording allows later presentation cues to run.

| Action | Arguments and behavior |
| --- | --- |
| `play`, `pause` | Operate the recording clock. |
| `speed`, `jog` | Signed `rate`. Jog drives the clock. |
| `seek` | `time` or `sec`. A cue can seek without the public seek method's pause. |
| `chapter` | Zero-based `index` within the exported timeline. |
| `controls` | `mode` or boolean `visible`. Modes are `always`, `hidden`, `button` and `on-complete`. |
| `scene` | Pass the scene fields in section 5 directly on the cue. |
| `aspect`, `crt` | `mode` or `enabled` respectively. |
| `crt-profile`, `crt-params` | `profile` when applicable, `params` and optional `duration`. |
| `crt-power-on`, `crt-power-off` | Animate tube power. Default durations are 2 and 0.8 seconds. |
| `glitch` or `sync-distortion` | Temporary jitter, drift, aberration and noise. Default 0.45 seconds. |
| `static` or `signal-loss` | Temporary noise, jitter and brightness change. Default 0.6 seconds. |
| `search-open`, `search-type` | Optional `row` and `col` for region scope, then `text` for a phrase. Requires search. |
| `search-key`, `search-select`, `search-close` | Send a `key`, select a result by `line` or close. A literal space as a legacy key cue means Insert. Use `search-type` for spaces in phrases. |
| `segment` | Select a legacy presentation segment by `index` or `id` when `segments` exists. |
| `handoff` | Complete the presentation and give control to the viewer. |

Use chapters for a continuous timeline. The older `segments` option switches separate sources and schedules their local actions. Recording loop and presentation `loop` are independent. The returned controller reports `getTime()`, `isActive()`, `isCompleted()`, `hasViewerControl()` and `currentSegment()`. The player owns ticking.

`takeControl()` clears future cues, presentation tweens and bursts. Playback and a camera move already dispatched to a monitor can continue. A host wanting immediate takeover can register the following before playback.

```js
p.element.addEventListener('pointerdown', () => p.takeControl(), {capture:true, once:true})
```

## 8. Optional live input

A host supplies transport, authentication and authorization. The player opens no network connection itself. `attachStream` detaches the prior session, creates a decoder and returns a session. `onInput(packet,meta)` receives encoded bytes and descriptive metadata. The initial hello requests a bootstrap unless the caller opts out.

* Options include `sendHello`, `wantBootstrap`, `readonly`, `captureKeyboard`, `captureMouse` and `alwaysMouse`. Readonly suppresses capture listeners. Enforce authorization on the receiving end.
* `feed(bytes)` decodes packets, renders and returns events. `sendKey(key,mods)`, `sendMouse(kind,col,row,button,mods)`, `sendPaste(text)`, `sendResize(rows,cols)` and `sendRaw(bytes)` send explicit input.
* Mouse tracking distinguishes button reporting, drag tracking and all motion. Press, release and wheel retain ordering. Pending movement flushes on the next animation frame or before a discrete mouse event, captured key or paste. Releasing outside the frame uses the last valid cell. Blur releases held buttons.
* `detach()` flushes pending mouse events, removes listeners and returns to local rendering. Live operation does not substitute viewer movement for the recorded pointer.

## 9. Verification and size

Use the same recording, build options and theme for comparisons. Count bytes before compression for format and source changes. Report packed frames separately to explain the executable contribution. Count the complete offline file separately for delivery. Compression varies with screen activity. A short example cannot establish an hourly size guarantee.

| Same nyan.th5 input | Search | Pointer | Complete HTML bytes |
| --- | --- | --- | ---: |
| Terminal | Off | Off | 71,513 |
| Terminal | Off | On | 76,229 |
| Terminal | On | On | 87,499 |
| Terminal and Classic | On | On | 110,127 |
| All five views | On | On | 122,772 |

These figures use default transport options. The published demos also carry presentation or loop settings. Per-module source and frame sizes are in [A39](SPEC.md#a39-chaptered-html-display-controls-and-optional-input-modules).

| Acceptance | Evidence to reproduce |
| --- | --- |
| Recorded motion and exact redraw | `examples/pointer.rs` and the Backmux `tests/check_html_chapters.cjs` test cover both synthetic chapters. Check sub-beat samples, the curved path, clicks and the projected tip at ±0.0001×. |
| Playback surface | `examples/panes.rs` records two independently updating regions and a terminal. `tests/check_html_surface.cjs` checks wheel zoom, click selection, grid text, scoped search, exclusion undo, seek and prompt displacement. |
| CRT contact | `tests/check_crt_ground.cjs` compares projected SVG and CSS contact points in 90 positions. |
| Panel movement | `tests/check_html_chapters.cjs` drags each visible edge in both orientations and checks the post in the socket and the fixed foot through height, curve and manual pivot changes. |
| Controls | `tests/check_player_controls.cjs` operates hardware, dials, settings, script bindings and handoff. |
| Views and embedding | `tests/check_html_views.cjs` checks tube proportions, side visibility, jog, search, viewport widths and two independent embeds. |
| Format and return channel | Run `cargo test`, `cargo clippy --all-targets -- -D warnings` and `cargo build --lib --target wasm32-unknown-unknown` in libth. |

The browser checks use Chromium. WebGL availability, mobile touch ergonomics, browser fullscreen policy and font metrics vary by device. The fixtures are generated by the recorder and contain synthetic data. They supplement testing with real sessions.
