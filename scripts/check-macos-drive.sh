#!/usr/bin/env bash
# Assert the File Provider binary uses the extension entry point and that
# nested Drive code is signed with the App Group entitlement.
set -euo pipefail
target="${1:?usage: check-macos-drive.sh <Tessera.app|TesseraFileProvider.appex>}"
if [[ -d "$target/Contents/PlugIns/TesseraFileProvider.appex" ]]; then
  appex="$target/Contents/PlugIns/TesseraFileProvider.appex"
  app="$target"
else
  appex="$target"
  app=""
fi
bin="$appex/Contents/MacOS/TesseraFileProvider"
test -x "$bin"
python3 - "$bin" <<'PY'
import struct, sys

path = sys.argv[1]
data = open(path, "rb").read()

MH_MAGIC_64 = 0xFEEDFACF
MH_CIGAM_64 = 0xCFFAEDFE
FAT_MAGIC = 0xCAFEBABE
FAT_CIGAM = 0xBEBAFECA
LC_SYMTAB = 0x2
LC_DYSYMTAB = 0xB
LC_SEGMENT_64 = 0x19
LC_MAIN = 0x80000028
N_TYPE = 0x0E
N_SECT = 0x0E
S_SYMBOL_STUBS = 0x8
INDIRECT_SYMBOL_LOCAL = 0x80000000
INDIRECT_SYMBOL_ABS = 0x40000000

def u32(buf, off, be=False):
    return struct.unpack_from(">I" if be else "<I", buf, off)[0]

def slices(buf):
    magic = u32(buf, 0, be=True)
    if magic in (FAT_MAGIC, FAT_CIGAM):
        be = magic == FAT_MAGIC
        nfat = u32(buf, 4, be=be)
        out = []
        for i in range(nfat):
            base = 8 + i * 20
            offset = u32(buf, base + 8, be=be)
            size = u32(buf, base + 12, be=be)
            out.append(buf[offset:offset + size])
        return out
    return [buf]

def symbol_name(buf, stroff, n_strx):
    if n_strx == 0:
        return b""
    end = buf.find(b"\x00", stroff + n_strx)
    return buf[stroff + n_strx:end]

def check_slice(buf):
    magic = struct.unpack_from("<I", buf, 0)[0]
    if magic == MH_CIGAM_64:
        raise SystemExit("big-endian Mach-O is not supported")
    if magic != MH_MAGIC_64:
        raise SystemExit("File Provider binary is not a 64-bit Mach-O file")
    ncmds = struct.unpack_from("<I", buf, 16)[0]
    off = 32
    entryoff = None
    symoff = nsyms = stroff = None
    indirectsymoff = nindirectsyms = None
    segments = []
    sections = []
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", buf, off)
        if cmd == LC_MAIN:
            entryoff = struct.unpack_from("<Q", buf, off + 8)[0]
        elif cmd == LC_SYMTAB:
            symoff, nsyms, stroff, _strsize = struct.unpack_from("<IIII", buf, off + 8)
        elif cmd == LC_DYSYMTAB:
            indirectsymoff, nindirectsyms = struct.unpack_from("<II", buf, off + 56)
        elif cmd == LC_SEGMENT_64:
            vmaddr, _vmsize, fileoff, _filesize = struct.unpack_from("<QQQQ", buf, off + 24)
            nsects = struct.unpack_from("<I", buf, off + 64)[0]
            segments.append((vmaddr, fileoff))
            sect_off = off + 72
            for _sect in range(nsects):
                sectname = buf[sect_off:sect_off + 16].split(b"\x00", 1)[0]
                addr, size = struct.unpack_from("<QQ", buf, sect_off + 32)
                offset = struct.unpack_from("<I", buf, sect_off + 48)[0]
                flags, reserved1, reserved2 = struct.unpack_from("<III", buf, sect_off + 64)
                sections.append((sectname, addr, size, offset, flags, reserved1, reserved2))
                sect_off += 80
        off += cmdsize
    if entryoff is None:
        raise SystemExit("File Provider binary is missing LC_MAIN")
    if None in (symoff, nsyms, stroff):
        raise SystemExit("File Provider binary is missing symbols")

    def fileoff_for_addr(addr):
        for sectname, sect_addr, size, offset, _flags, _r1, _r2 in sections:
            if sect_addr <= addr < sect_addr + size:
                return offset + (addr - sect_addr)
        for vmaddr, fileoff in segments:
            if vmaddr <= addr:
                return fileoff + (addr - vmaddr)
        return None

    defined = None
    found_symbol = False
    for i in range(nsyms):
        n_strx, n_type, n_sect, n_desc, n_value = struct.unpack_from("<IBBHQ", buf, symoff + i * 16)
        if symbol_name(buf, stroff, n_strx) != b"_NSExtensionMain":
            continue
        found_symbol = True
        if (n_type & N_TYPE) == N_SECT:
            defined = n_value
            break
    if not found_symbol:
        raise SystemExit("File Provider binary is missing the extension entry point.")

    candidates = set()
    if defined is not None:
        mapped = fileoff_for_addr(defined)
        if mapped is not None:
            candidates.add(mapped)
    if indirectsymoff is not None and nindirectsyms:
        symbols = []
        for i in range(nsyms):
            n_strx = struct.unpack_from("<I", buf, symoff + i * 16)[0]
            symbols.append(symbol_name(buf, stroff, n_strx))
        for sectname, addr, size, offset, flags, reserved1, reserved2 in sections:
            if (flags & 0xFF) != S_SYMBOL_STUBS or reserved2 == 0:
                continue
            count = size // reserved2
            for i in range(count):
                index = reserved1 + i
                if index >= nindirectsyms:
                    continue
                sym_index = struct.unpack_from("<I", buf, indirectsymoff + index * 4)[0]
                if sym_index & (INDIRECT_SYMBOL_LOCAL | INDIRECT_SYMBOL_ABS):
                    continue
                if sym_index < len(symbols) and symbols[sym_index] == b"_NSExtensionMain":
                    candidates.add(offset + i * reserved2)
    if entryoff not in candidates:
        raise SystemExit(
            "File Provider LC_MAIN does not point at the extension entry point."
        )

for piece in slices(data):
    check_slice(piece)
print("File Provider entry point is _NSExtensionMain")
PY
ents="$(codesign -d --entitlements - "$appex" 2>&1 || true)"
printf '%s\n' "$ents"
if ! printf '%s\n' "$ents" | grep -q "group.storage.tessera.desktop"; then
  echo "File Provider signature is missing the App Group entitlement." >&2
  exit 1
fi
codesign --verify --deep --strict --verbose=2 "$appex"
if [[ -n "$app" ]]; then
  codesign --verify --deep --strict --verbose=2 "$app"
  if [[ -x "$app/Contents/MacOS/tessera-register-domain" ]]; then
    codesign --verify --deep --strict --verbose=2 "$app/Contents/MacOS/tessera-register-domain"
  fi
  helper_ents="$(codesign -d --entitlements - "$app" 2>&1 || true)"
  printf '%s\n' "$helper_ents"
  sig="$(codesign -dv "$app" 2>&1 || true)"
  printf '%s\n' "$sig"
  if ! printf '%s\n' "$sig" | grep -Eq "Signature=|Authority="; then
    if ! codesign -dv "$bin" 2>&1 | grep -q "Signature"; then
      echo "Drive binaries are missing a code signature." >&2
      exit 1
    fi
  fi
fi
echo "macOS Drive binary checks passed for $(uname -m)"
