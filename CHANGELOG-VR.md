# VR changelog

VR changes in this fork. A release `X.Y.Z-vr.N` is VODKA X.Y.Z with these changes; VODKA's own changes are in [CHANGELOG.md](CHANGELOG.md).

## 0.9.2-vr.1 (2026-12-23) - VR on VODKA 0.9.2

- Built on VODKA 0.9.2; the changes of VODKA 0.9.0, 0.9.1 and 0.9.2 are in [CHANGELOG.md](CHANGELOG.md).
- The VR settings are translated into Vietnamese, the language VODKA 0.9.2 adds.

## 0.8.1-vr.1 (2026-12-19) - VR on VODKA 0.8.1

- Built on VODKA 0.8.1; the changes of VODKA 0.8.0 and 0.8.1 are in [CHANGELOG.md](CHANGELOG.md).
- The VR settings are a VR tab in the redesigned F10 menu, shown while you play in VR, and in Settings > VR in the redesigned launcher.
- Play in VR with Resolution on Auto draws at the game's own size again. Since VODKA 0.8.0, Auto follows the primary monitor, so on an ultrawide monitor the headset got a 3440x1440 picture: fewer pixels and jagged edges. A size chosen in Settings still holds.

## 0.7.7-vr.1 (2026-12-17) - VR on VODKA 0.7.7

- Built on VODKA 0.7.7; the changes of VODKA 0.7.6 and 0.7.7 are in [CHANGELOG.md](CHANGELOG.md).

## 0.7.5-vr.1 (2026-12-15) - VR settings in game, controller map pointer

- Built on VODKA 0.7.5; the changes of VODKA 0.7.4 and 0.7.5 are in [CHANGELOG.md](CHANGELOG.md).
- The VR settings are on a VR page of the in-game F10 menu and in `settings.ini` (`[vr]`), shared with the launcher's Settings > VR tab. Most take effect at once, including the 3D method, field of view, world scale and eye resolution; starting mode, motion controllers and hands apply at the next start. Settings changed in the launcher's VR tab before are carried over once.
- Head movement is no longer a setting: in `immersive` your head always moves the game's camera.
- The right controller points at the map: the trigger clicks (waypoints), holding it drags, the right stick zooms. Both controllers are drawn, with a beam from the right one while it points at the map.
- Hybrid 3D no longer shows the hands and arms twice.

## 0.7.3-vr.1 (2026-12-14) - VR on VODKA 0.7.3

- Built on VODKA 0.7.3; the changes of VODKA 0.7.2 and 0.7.3 are in [CHANGELOG.md](CHANGELOG.md).
- Play in VR and Settings > VR are in the redesigned launcher.
- Report issue, after a crash, opens this fork's issues.

## 0.7.1-vr.1 (2026-12-14) - VR on VODKA 0.7.1

- Built on VODKA 0.7.1; its own changes are in [CHANGELOG.md](CHANGELOG.md).

## 0.7.0-vr.2 (2026-12-13) - VR picture and third-person fixes

- Third person: turning your head turns the camera where it stands, behind the player, on foot and in vehicles, instead of swinging it round the player. The right stick still swings it round.
- No grain or pixelation while driving fast: the game's camera changes its field of view with speed, and the wider VR field of view now follows it every frame, so the upscaler keeps its history.
- The game's motion blur, aim and speed vignette and heat haze are off in VR, whatever the settings say.
- Depth 3D: where one eye pixel covers more than one of the game's pixels, its colour is averaged over them, so fine detail (wires, leaves, fences) shimmers less as you move.

## 0.7.0-vr.1 (2026-12-13) - VR

VR for VODKA v0.7.0 through OpenXR, ported from larp-vr. See [docs/vr.md](docs/vr.md).

- Immersive 3D at true scale, made from each frame and its depth, with head tracking (6DoF), or a curved virtual screen; Ctrl+F11 switches.
- Motion controllers as the gamepad, with rumble; in first person the hands and gun follow them (experimental).
- The HUD on its own panel, and no depth of field in VR.
- Launcher: Play in VR right of Play, a VR tab in Settings, and updates from this fork's releases (BVRMods/vodka-vr) instead of upstream VODKA's.

## larp-vr 1.3.1-vr.1 (2026-12-11) - AMD and Intel Arc packages

- Built on larp 1.3.1.
- AMD and Intel Arc packages beside the NVIDIA one: each is that card's own build with the same VR changes. Untested in VR.
- Your own launch settings go in `user.ps1` or `user.env` beside `options.ini`, and survive updates. They are read after the `vr_*` options.

## larp-vr 1.3.0-vr.3 (2026-12-11) - Mono, vehicles, recentring

- `vr_3d = mono`: both eyes see one flat picture, for slower cards.
- In immersive the right stick turns left and right only; your head looks up and down. Menus get the stick's up and down again.
- In a vehicle the view stays level, and getting in faces you to its front.
- The view recentres by itself the first time play shows.
- The view stays wide after cut scenes.

## larp-vr 1.3.0-vr.2 (2026-12-09) - No depth of field, gun fix

- The game's depth of field is off in VR, so near things like your hands are sharp. It needs the `vr` shader in `shader-replace`.
- Hands: the gun no longer turns top-first and points down after being held a while without aiming.

## larp-vr 1.3.0-vr.1 (2026-12-09) - Immersive and hands by default

- Built on larp 1.3.0.
- Immersive and the hands on the controllers are the defaults (`vr_mode = immersive`, `vr_hands = yes`).
- Watches and other things worn on a wrist stay on the hand, and the gun and the watch no longer lag behind it.
- In a vehicle the hands keep the game's pose on the wheel or stick. Flying, the view follows the plane's pitch.
- The middle of the HUD is cut out for the crosshair only while you hold a weapon. Full-screen overlays go on the HUD panel whole.
- Sharper near edges in immersive, and the screen's 3D uses the same view. Switching modes no longer freezes.
- `vr_3d = pairs` (experimental): the game draws each eye in turn with the world held still for the right eye.

## larp-vr 1.2.4-vr.1 (2026-12-07) - Smoother motion, hands on the controllers

- Built on larp 1.2.4.
- `vr_predict`: walking, driving and turning are smoothed between the game's frames in immersive (off by default).
- Menus, loading and cut scenes switch to the screen in immersive, and back when you have control again.
- Hair stays on characters' heads when your head moves the camera.
- `vr_hands` (experimental): in first person your hands follow the controllers, and the gun sits in your right hand and shoots where it points.
- The controllers' gamepad slot stays connected, so the game no longer loses the pad.

## larp-vr 1.2.3-vr.1 (2026-12-07) - VR

- VR output through OpenXR: a curved 3D screen made from the game's depth, or immersive at true scale with head tracking, a field of view widened to the headset's, and leaning and ducking that move the game's camera.
- The corner HUD and menus on a panel that floats in the room in immersive.
- VR controllers as the gamepad, with rumble.
- F11 recentres; Ctrl+F11 switches between the screen and immersive.
