# CPU documentation: Marvell Kirkwood 88F6281

The Iomega ix2-200 uses a Marvell Kirkwood **88F6281** SoC (ARMv5TE-compliant
Marvell Sheeva 88SV131 core with 256 KB L2 cache).

| File | Document | Pages | Source |
|------|----------|-------|--------|
| `88F6281_Hardware_Specifications.pdf` | 88F6281 Hardware Specifications (datasheet) — Doc. No. MV-S104859 | 140 | https://lafibre.info/images/free/201101_Marvell_Kirkwood_88F6281_2_Hardware_Spec.pdf |
| `88F6281_Functional_Specifications.pdf` | 88F6281, 88F6192, and 88F6180 Functional Specifications (reference manual) | 794 | https://lafibre.info/images/free/201101_Marvell_Kirkwood_88F6281_3_Functional_Spec.pdf |

Mirrors:

- Hardware Specifications: https://kiljan.org/downloads/ix2-200/Marvell%2088F6281%20Hardware%20Specifications.pdf
- Functional Specifications: https://www.13thmonkey.org/documentation/Hardware/mv88f6281.pdf

## What is in each document

- **Hardware Specifications** — pinout, package, electrical characteristics,
  clock/reset, power, and configuration straps. Use this for board-level work.
- **Functional Specifications** — programmer's reference: CPU core, memory map,
  DDR2 controller, peripherals (SATA, Gigabit Ethernet, USB, PCIe, TDM, NAND/SPI,
  UART, etc.), and register descriptions. Use this for firmware/U-Boot/OS work.

## Related Marvell documents (not included here)

- *Unified Layer 2 (L2) Cache for Sheeva CPU Cores Addendum*, Doc No. MV-S104858
- *88F6180/6190/6192/6281 Functional Errata, Interface Guidelines, and Restrictions*, Doc No. MV-S501157
- *88F6180/6190/6192/6281 Design Guide*, Doc No. MV-S301398

# Ethernet PHY documentation: Marvell Alaska 88E1116R

The ix2-200's external Gigabit PHY is a Marvell **88E1116R**
(PHY ID `0x01410e40`, MDIO address 11, RGMII). Marvell publishes the product
brief and technical product brief but not the full register-level datasheet.

| File | Document | Pages | Source |
|------|----------|-------|--------|
| `88E1116R_product_brief_2007.pdf` | 88E1116R Product Brief (features/overview) | 2 | http://datasheet.octopart.com/88E1116R-A0-NNC1C000-Marvell-datasheet-180622279.pdf |
| `88E1116R_technical_product_brief_2011.pdf` | 88E1116R Technical Product Brief — Doc. No. MV-S105539-00 | 16 | https://cdn.icstop.com/upload/pdfs/a8/45/a845cf408f2d1db2117391931aefd74a.pdf |

Public documentation notes: 88E1116R supports Energy Detect / Energy Detect+
and Coma mode, but the product/technical briefs do **not** advertise Wake-on-LAN
or EEE. Register page `0x11` (the WOL page used by 88E1318S/88E1510) is not
implemented on this PHY.

# Related analysis

- [`rust-restic-rest-rx-path.html`](rust-restic-rest-rx-path.html) — illustrated
  end-to-end receive path (GbE → page_pool/GRO/TCP → rust-restic-rest →
  O_DIRECT/splice/page cache → SATA SSD) with measured bottlenecks and CPU
  profile charts.
