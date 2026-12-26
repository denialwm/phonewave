import xml.etree.ElementTree as ET
import os
from pathlib import Path

root = ET.parse(os.environ["X"])
music = root.find(".//profile[@name='Music']/data")
sp = music.find("endpoint_type[@id='speaker']")
preset = sp.find("include").get("ieq_preset")
bands = root.findall(
    ".//preset[@id='%s'][@type='ieq']/data/ieq-bands/band_ieq" % preset
)
assert len(bands) == 20


def param(tag):
    v = sp.find(tag) if sp.find(tag) is not None else music.find(tag)
    v = v.get("value")
    return int(v == "true") if v in ("true", "false") else int(v)


with open("preset.h", "w") as f:
    for name in ("frequency", "target"):
        print(
            "static const int "
            + name
            + "[] = {"
            + ",".join(str(int(b.get(name))) for b in bands)
            + "};",
            file=f,
        )
    print(
        "extern void dap_cpdp_ieq_bands_set(void*,int,const int*,const int*);", file=f
    )
    settings = [
        "reverb-suppression-amount",
        "reverb-suppression-enable",
        "ieq-amount",
        "ieq-enable",
        "surround-boost",
        "surround-decoder-enable",
        "volume-leveler-in-target",
        "volume-leveler-out-target",
        "volume-leveler-amount",
    ]
    print("static void profile(void* d){", file=f)
    print("dap_cpdp_ieq_bands_set(d,20,frequency,target);", file=f)
    for name in settings:
        fn = (
            "dap_cpdp_"
            + name.replace("reverb-suppression", "rs").replace("-", "_")
            + "_set"
        )
        print(f"extern void {fn}(void*,int); {fn}(d,{param(name)});", file=f)
    print(
        "extern void dap_cpdp_volume_leveler_enable_set(void*,int); dap_cpdp_volume_leveler_enable_set(d,0);",
        file=f,
    )
    print("}", file=f)
