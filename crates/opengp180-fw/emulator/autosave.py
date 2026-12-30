# SPDX-License-Identifier: GPL-3.0-only
"""Drive the real ARM GLOBAL menu and write two generations without SAVE."""
import sys
from pathlib import Path
from verify import GLOBAL, Save, check_punky
from nor import PARA, image


class Setup(Save):
    # Each poll advances 64 ms. Settings are due 13 polls after K3.
    commit_at,finish_at = 50,70
    prefix = "engine-"

    def button(self,n):
        if n in (6,7):
            return GLOBAL
        if n in (20,21):
            return PARA
        return 0

    def detents(self,n):
        if n == 14:
            return (3,0,0,0) # PARA highlights Engine
        if n == 31:
            return (0,1,0,0) # K1 sets ECO
        return (0,0,0,int(n==38)) # K3 enables Auto Save


class Edit(Save):
    # Preset due 10 polls after the last edit.
    commit_at,finish_at = 32,58
    prefix = "autosave-"

    def button(self,n):
        return 0

    def detents(self,n):
        return (0,int(n in (17,23)),0,0)


def run(elf,app):
    flash=image(app)
    first=Setup(elf,flash,1,1,None)
    check_punky(first)
    g=first.detail + 1544
    assert flash[g+22]==1 and flash[g+61]==1
    base=Save(elf,flash,1,0,None)
    edited=Edit(elf,flash,2,1,None)
    check_punky(edited, source=4)
    assert edited.row!=base.row
    loaded=Save(elf,flash,2,0,None)
    assert loaded.row==edited.row
    print("PASS GLOBAL Engine K1 ECO, K3 Auto Save, K1 Src A 2 to 4 in one commit, "
          "two cold starts, independent 800/600 ms quiet periods")


if __name__ == "__main__":
    run(*map(Path,sys.argv[1:]))
