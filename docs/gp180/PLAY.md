# Playing OpenGP180 R5.1

[Installation](INSTALL.md) · [Download R5.1](https://github.com/freedomcomedelivery/OpenGP180/releases/tag/gp180-r5.1) · [Подробное руководство на русском](../GP180.ru.md)

Start with MASTER down. On a fresh installation **1A Punky** is the high-gain example from OpenGP150. Press **B** for a clean sound. The other 98 slots start with the same clean preset and save independently. Raise MASTER slowly. It controls the overall output. The three knobs under the screen change the selected block.

## Battery

![Live Set with the charging indicator at a simulated 73 percent](38-Battery-Charging.png)

On Home and Live Set, look below MASTER. The sample screen shows **73%+** with charging active. The value is an estimate from the cell voltage. Give it about two seconds after power-on. It changes gradually to avoid jumps when you plug in USB. A cable can supply power without actively charging the battery. The plus sign follows the charger status.

## Save your first sound

1. If you want to keep the original sound, turn off **GLOBAL → ENGINE → Auto Save** before editing.
2. On the chain screen, turn PARA to select a block. Press it to edit. Hold a block key such as AMP to reach its settings. Use BACK to return.
3. Hold PARA on the chain screen to edit the chain. K1 moves the block, K2 changes its type and K3 changes routing.
4. Press SAVE once. Use K2 to choose a destination, K1 to move the cursor and K3 to change a character. Press SAVE again to write, or BACK to cancel the save dialog.

| Chain editor | Amp parameters | Scenes |
| :---: | :---: | :---: |
| ![Block order and routing](03-Chain.png) | ![Amp gain, volume and EQ](02-Amp.png) | ![Scenes](25-Scene.png) |

## Footswitches

Press MODE to cycle through the five rows below. In Preset, pressing the active switch again toggles bypass.

| Mode | A | B | C |
| --- | --- | --- | --- |
| Preset | First slot | Second slot | Third slot |
| Stomp | FS A assignment | FS B assignment | FS C assignment, initially Tap Tempo |
| Scene | Previous scene | Next scene | Next scene |
| Hybrid | Next preset | Next scene | FS C assignment, initially Tap Tempo |
| Setlist | Previous song | Next song | Tap tempo, hold for next scene |

In **Setlist**, turn K1 to pick a list and PARA to pick a song. Hold PARA to load the song with its preset, scene and tempo. Tap C in time with the band. Hold C for the next scene without changing songs. A list holds up to 32 songs.

To change the Stomp or Hybrid action, open **Suite → Stomp Deck → FS C / SW A** and save the assignment in the preset. R4 assignments survive the update.

## Use your own presets and files

Connect the running pedal by USB. In **OpenGP180 Suite**, check for **OPENGP180 USB** and select a destination under **Presets**. P001 maps to 1A and P099 to 33C. Use **Export .ogp** to keep the original sound with its scenes and mappings. Select **Import .ogp**, listen and SAVE. Auto Save can write changes during auditioning.

Use **Vault** to load the files that referenced slots need. Save the resulting chain in a preset. A preset contains slot numbers, so keep the original files and use the same slot numbers on another pedal. Replacing a slot changes every preset that uses it.

| Library | Slots | How to use it |
| --- | --- | --- |
| NAM | 1–15 | Load a compatible model, then select the slot in the NAM block. Existing native SnapTone profiles use their own storage. |
| CAB IR | 1–10 | Load a compatible WAV and select the IR in CAB. The DSP uses up to 1,024 mono samples or 960 per stereo channel. |
| User FX | 1–8 | Upload an `.ogfx` up to 32 KiB. Only use plugins you trust, since they run native code on the pedal. |

In **Rig → LCD Maker**, edit the widgets and controls, enable the layout and send it to the pedal. For Home, select the Custom view. The three layouts below are independent.

| Home | FX Edit | Stomp Deck |
| :---: | :---: | :---: |
| ![Custom Home](35-Suite-Home.png) | ![Custom FX Edit](36-Suite-FX.png) | ![Custom Stomp Deck](37-Suite-Stomp.png) |

## External pedal and MIDI

- For an expression pedal, open **GLOBAL → MIDI/EXP → EXP Pedal**, set Jack 1 to Ext EXP and connect via TRS. Start EXP Cal. Hold heel down for one second and press SAVE. Repeat with toe down. Verify the full sweep. The GP-180 uses an external expression pedal.
- In **MIDI Mapper**, select a target, press Learn and send a CC. Save the preset. In the Factory profile, Program Change 0, 1 and 2 select A, B and C in the current bank. Send CC 0 with value 0–32 first to specify the bank. Program Change 3–98 selects slots directly. To recall 1A from any bank, send CC 0 value 0 and then PC 0. For wireless control, enable BT on the GP-180. If using a Chocolate Plus, disconnect any competing Bluetooth connection to a computer before restarting the controller.
- Enable MIDI TX for feedback. With the Chocolate Plus in Program Change A and its first group, the first three switches send PC 0, 1 and 2. In Factory mode they select A, B and C in the current bank.

## Preset transfer formats

| Task | What is transferred |
| --- | --- |
| Read or write one preset or a bank of three via BLE SysEx D5 | Each 52-byte preset carries block order, enable flags, three parameters per block, a SnapTone number and the output level. |
| Move a complete preset via Suite over USB | Use `.ogp` to include the full block settings, scenes and control mappings. Load referenced models, IRs and User FX separately. |

[What we tested on hardware](../GP180-hardware.md) · [Report a problem](https://github.com/freedomcomedelivery/OpenGP180/issues)
