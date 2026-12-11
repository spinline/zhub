# Radio compatibility

## Hardware

SONOFF ZBDongle-E ("Zigbee 3.0 USB Dongle Plus V2", EFR32MG21) with Nerivec's OpenThread
RCP build `sonoff_zbdonglee_openthread_rcp_2026.6.2_3.1.2_460800_sw_flow.gbl`: 460800 baud,
XON/XOFF flow control (`--baudrate 460800 --flow-control software`; both must match the
firmware build). On Keenetic the "USB to Serial Port Converters" component must be
installed. The dongle is a USB 2.0 device; a USB 3 port only adds 2.4 GHz noise.

Some sleepy devices such as SONOFF TRVZB may fail direct MAC association; pair them through a router (e.g. a Hue light). After that they can
rejoin the dongle directly.

### Install OpenThread RCP from the web UI

If the configured serial port doesn't answer as an OpenThread RCP at startup, open
Zhub's web URL. The **Dongle firmware** screen identifies the attached USB model
and asks for an OpenThread RCP `.gbl` file for that model.

| Dongle | Entering the bootloader |
| --- | --- |
| SONOFF ZBDongle-E, Dongle-PMG24, Dongle Lite MG21 (LMG21) | Automatic |
| SMLIGHT SLZB-07, SLZB-07MG24 | Hold FLSH to GND while reconnecting USB, following [SMLIGHT's instructions](https://smlight.tech/support/manuals/books/slzb-07pxmgx/page/device-update) |

Some ZBDongle-E units use a shared USB identifier and may require model confirmation.
Zhub validates the image for the detected model, shows when the flash completes
and the dongle restarts, and opens its normal interface after the radio answers
over Spinel. It saves the image's serial settings for subsequent starts.

The setup page can identify EmberZNet, Z-Stack, Spinel, Silicon Labs CPC and Gecko
bootloader responses on the configured serial port. Firmware upload requires a
supported dongle model.
