# VR changelog

VR changes in this fork. A release `X.Y.Z-vr.N` is VODKA X.Y.Z with these changes; VODKA's own changes are in [CHANGELOG.md](CHANGELOG.md).

## 0.7.7-vr.1 - VR on VODKA 0.7.7

- Built on VODKA 0.7.7; the changes of VODKA 0.7.6 and 0.7.7 are in [CHANGELOG.md](CHANGELOG.md).

## 0.7.5-vr.1 - VR settings in game, controller map pointer

- Built on VODKA 0.7.5; the changes of VODKA 0.7.4 and 0.7.5 are in [CHANGELOG.md](CHANGELOG.md).
- The VR settings are on a VR page of the in-game F10 menu and in `settings.ini` (`[vr]`), shared with the launcher's Settings > VR tab. Most take effect at once, including the 3D method, field of view, world scale and eye resolution; starting mode, motion controllers and hands apply at the next start. Settings changed in the launcher's VR tab before are carried over once.
- Head movement is no longer a setting: in `immersive` your head always moves the game's camera.
- The right controller points at the map: the trigger clicks (waypoints), holding it drags, the right stick zooms. Both controllers are drawn, with a beam from the right one while it points at the map.
- Hybrid 3D no longer shows the hands and arms twice.

## 0.7.3-vr.1 - VR on VODKA 0.7.3

- Built on VODKA 0.7.3; the changes of VODKA 0.7.2 and 0.7.3 are in [CHANGELOG.md](CHANGELOG.md).
- Play in VR and Settings > VR are in the redesigned launcher.
- Report issue, after a crash, opens this fork's issues.

## 0.7.1-vr.1 - VR on VODKA 0.7.1

- Built on VODKA 0.7.1; its own changes are in [CHANGELOG.md](CHANGELOG.md).

## 0.7.0-vr.2 - VR picture and third-person fixes

- Third person: turning your head turns the camera where it stands, behind the player, on foot and in vehicles, instead of swinging it round the player. The right stick still swings it round.
- No grain or pixelation while driving fast: the game's camera changes its field of view with speed, and the wider VR field of view now follows it every frame, so the upscaler keeps its history.
- The game's motion blur, aim and speed vignette and heat haze are off in VR, whatever the settings say.
- Depth 3D: where one eye pixel covers more than one of the game's pixels, its colour is averaged over them, so fine detail (wires, leaves, fences) shimmers less as you move.

## 0.7.0-vr.1 - VR

VR for VODKA v0.7.0 through OpenXR, ported from larp-vr. See [docs/vr.md](docs/vr.md).

- Immersive 3D at true scale, made from each frame and its depth, with head tracking (6DoF), or a curved virtual screen; Ctrl+F11 switches.
- Motion controllers as the gamepad, with rumble; in first person the hands and gun follow them (experimental).
- The HUD on its own panel, and no depth of field in VR.
- Launcher: Play in VR right of Play, a VR tab in Settings, and updates from this fork's releases (BVRMods/vodka-vr) instead of upstream VODKA's.
