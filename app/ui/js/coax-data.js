// Coax loss catalog, read by the UI and by the server (crates/pathless-engine/src/coax.rs), which
// parses everything after "export default" as JSON. Keep it plain JSON down there, without comments.
//
// Loss is in dB per 100 ft at refMhz. A cable has either the maker's own formula,
// k1 * sqrt(MHz) + k2 * MHz, or published [MHz, dB per 100 ft] points, joined by a straight line.
// The two pigtails are published in dB per metre (2.2 and 1.6) and only from 1000 MHz up, so that
// value is used unchanged, which reads a little high at 915 MHz.
// One reference frequency is enough: from 902 to 928 MHz the loss moves by about 1 percent.
//
// connectorLossDb is a default, not a measurement. Published maximums are 0.05 dB for a straight N
// plug (EZ-400-NMH-X) and 0.1 dB for a right-angle one (EZ-400-NMH-RA-X); the higher is used.
export default {
  "refMhz": 915,
  "connectorLossDb": 0.1,
  "connectorSource": "https://fairviewmicrowave.com/content/dam/infinite-electronics/product-assets/fairview-microwave/product-datasheets/EZ-400-NMH-RA-X.pdf",
  "limits": { "lengthFt": 2000, "connectors": 20, "connectorLossDb": 3 },
  "cables": [
    {"id": "micro-1.13", "name": "1.13 mm pigtail (U.FL)", "group": "Pigtail and jumper", "maker": "Fairview FMCA11039", "points": [[1000, 67.06]], "source": "https://fairviewmicrowave.com/content/dam/infinite-electronics/product-assets/fairview-microwave/product-datasheets/FMCA11039-10CM.pdf"},
    {"id": "micro-1.37", "name": "1.37 mm pigtail (U.FL)", "group": "Pigtail and jumper", "maker": "Taoglas PRT.001221", "points": [[1000, 48.77]], "source": "https://www.taoglas.com/specifications/1.37_Micro_Coax_DoubleShielding_001221_Taoglas.pdf"},
    {"id": "rg-174", "name": "RG-174", "group": "Pigtail and jumper", "maker": "Belden 8216", "points": [[900, 31.0], [1000, 34.0]], "source": "https://catalog.belden.com/techdata/en/8216_techdata.pdf"},
    {"id": "rg-316", "name": "RG-316", "group": "Pigtail and jumper", "maker": "Belden 83284", "points": [[900, 27.3], [1000, 29.0]], "source": "https://catalog.belden.com/techdata/en/83284_techdata.pdf"},
    {"id": "lmr-100a", "name": "LMR-100A", "group": "Pigtail and jumper", "maker": "Times Microwave", "k1": 0.70914, "k2": 0.00174, "source": "https://www.rfparts.com/old_site/pdf_docs/LMR/LMR-100A.pdf"},
    {"id": "lmr-195", "name": "LMR-195", "group": "Thin", "maker": "Times Microwave", "k1": 0.356859, "k2": 0.00047, "source": "https://www.rfparts.com/old_site/pdf_docs/LMR/LMR-195.pdf"},
    {"id": "lmr-200", "name": "LMR-200", "group": "Thin", "maker": "Times Microwave", "k1": 0.3209, "k2": 0.00033, "source": "https://www.rfparts.com/old_site/pdf_docs/LMR/LMR-200.pdf"},
    {"id": "lmr-240", "name": "LMR-240", "group": "Thin", "maker": "Times Microwave", "k1": 0.24208, "k2": 0.00033, "source": "https://www.rfparts.com/old_site/pdf_docs/LMR/LMR-240.pdf"},
    {"id": "rg-58", "name": "RG-58 (solid center)", "group": "Thin", "maker": "Belden 8240", "points": [[900, 13.7], [1000, 14.5]], "source": "https://catalog.belden.com/techdata/en/8240_techdata.pdf"},
    {"id": "rg-58a", "name": "RG-58 (stranded center)", "group": "Thin", "maker": "Belden 8259", "points": [[900, 21.1], [1000, 22.8]], "source": "https://catalog.belden.com/techdata/en/8259_techdata.pdf"},
    {"id": "rg-8x", "name": "RG-8X", "group": "Thin", "maker": "Belden 9258", "points": [[900, 10.7], [1000, 11.2]], "source": "https://catalog.belden.com/techdata/en/9258_techdata.pdf"},
    {"id": "lmr-400", "name": "LMR-400", "group": "Thick", "maker": "Times Microwave", "k1": 0.12229, "k2": 0.00026, "source": "https://www.qsl.net/o/ok1mkq/technika/draty_koaxy/koaxy/tms/lmr400.pdf"},
    {"id": "lmr-400-uf", "name": "LMR-400 UltraFlex", "group": "Thick", "maker": "Times Microwave", "points": [[900, 4.7], [1500, 6.2]], "source": "https://fairviewmicrowave.com/content/dam/infinite-electronics/product-assets/fairview-microwave/product-datasheets/LMR-400-UF.pdf"},
    {"id": "belden-7810a", "name": "RF 400 (Belden 7810A)", "group": "Thick", "maker": "Belden 7810A", "points": [[900, 3.8], [1500, 5.1]], "source": "https://catalog.belden.com/techdata/en/7810A_techdata.pdf"},
    {"id": "belden-9913", "name": "Low-loss RG-8 (Belden 9913)", "group": "Thick", "maker": "Belden 9913", "points": [[900, 4.1], [1000, 4.4]], "source": "https://catalog.belden.com/techdata/en/9913_techdata.pdf"},
    {"id": "rg-8", "name": "RG-8", "group": "Thick", "maker": "Belden 8237", "points": [[900, 6.9], [1000, 7.4]], "source": "https://catalog.belden.com/techdata/en/8237_techdata.pdf"},
    {"id": "rg-213", "name": "RG-213", "group": "Thick", "maker": "Belden 8267", "points": [[900, 7.6], [1000, 8.0]], "source": "https://catalog.belden.com/techdata/en/8267_techdata.pdf"},
    {"id": "lmr-600", "name": "LMR-600", "group": "Thick", "maker": "Times Microwave", "k1": 0.07555, "k2": 0.00026, "source": "https://www.rfparts.com/old_site/pdf_docs/LMR/LMR-600.pdf"},
    {"id": "lmr-900", "name": "LMR-900", "group": "Thick", "maker": "Times Microwave", "k1": 0.05177, "k2": 0.00016, "source": "https://www.rfparts.com/old_site/pdf_docs/LMR/LMR-900.pdf"},
    {"id": "ldf4-50a", "name": "1/2 inch hardline (LDF4-50A)", "group": "Hardline", "maker": "Andrew LDF4-50A", "points": [[894, 2.08], [960, 2.17]], "source": "https://www.qsl.net/o/ok1mkq/technika/draty_koaxy/koaxy/andrew/ldf4-50a.pdf"},
    {"id": "ava5-50", "name": "7/8 inch hardline (AVA5-50)", "group": "Hardline", "maker": "CommScope AVA5-50", "points": [[894, 1.126], [960, 1.171]], "source": "https://portal.powertec.com.au/sites/default/files/2024-11/ACC-CS-00049-Product-Specifications.pdf"}
  ]
}
