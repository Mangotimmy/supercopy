
import pefile, hashlib, json, struct, os, ctypes
PATH = r"C:\Users\Atszl\Desktop\supercopy\FastCopy\FastCopy.exe"
OUT = r"C:\Users\Atszl\AppData\Local\Temp\fc_resources"
data=open(PATH,'rb').read(); pe=pefile.PE(PATH); sha=hashlib.sha256(data).hexdigest().upper()
info={"path":PATH,"size":len(data),"sha256":sha,"machine":hex(pe.FILE_HEADER.Machine),"subsystem":pe.OPTIONAL_HEADER.Subsystem,
 "characteristics":hex(pe.FILE_HEADER.Characteristics),"timestamp":pe.FILE_HEADER.TimeDateStamp,"imagebase":hex(pe.OPTIONAL_HEADER.ImageBase),
 "entrypoint":hex(pe.OPTIONAL_HEADER.AddressOfEntryPoint),"dllchars":hex(pe.OPTIONAL_HEADER.DllCharacteristics),
 "sections":[{"name":s.Name.rstrip(b"\x00").decode(errors="replace"),"va":hex(s.VirtualAddress),"vsize":s.Misc_VirtualSize,"rawptr":hex(s.PointerToRawData),"rawsize":s.SizeOfRawData,"chars":hex(s.Characteristics)} for s in pe.sections],
 "imports":[],"delay_imports":[],"overlay":len(data)-pe.sections[-1].PointerToRawData-pe.sections[-1].SizeOfRawData}
for e in getattr(pe,"DIRECTORY_ENTRY_IMPORT",[]): info["imports"].append({"dll":e.dll.decode(),"symbols":[i.name.decode() if i.name else "ord_%d"%i.ordinal for i in e.imports]})
for e in getattr(pe,"DIRECTORY_ENTRY_DELAY_IMPORT",[]): info["delay_imports"].append({"dll":e.dll.decode(),"symbols":[i.name.decode() if i.name else "ord_%d"%i.ordinal for i in e.imports]})
res={}
def walk(d,p):
    for e in d.entries:
        n=str(e.name) if e.name is not None else e.id; pp=p+[n]
        if hasattr(e,"directory"): walk(e.directory,pp)
        else:
            x=e.data.struct; res.setdefault(str(pp[0]),[]).append({"id":pp[1],"lang":pp[2],"rva":x.OffsetToData,"size":x.Size,"offset":pe.get_offset_from_rva(x.OffsetToData)})
walk(pe.DIRECTORY_ENTRY_RESOURCE,[])

def parse_dialog(blob):
    off=0; dlgVer,=struct.unpack_from('<H',blob,off); sig,=struct.unpack_from('<H',blob,off+2)
    assert dlgVer==1 and sig==0xFFFF,(dlgVer,sig)
    off=4
    helpID,exStyle,style=struct.unpack_from('<III',blob,off); off+=12
    cItems,=struct.unpack_from('<H',blob,off); off+=2
    x,y,cx,cy=struct.unpack_from('<hhhh',blob,off); off+=8
    def rso(off):
        v,=struct.unpack_from('<H',blob,off)
        if v==0: return None,off+2
        if v==0xFFFF:
            o,=struct.unpack_from('<H',blob,off+2); return ("ord",o),off+4
        s=b''; o2=off
        while blob[o2:o2+2]!=b'\x00\x00': s+=blob[o2:o2+2]; o2+=2
        return s.decode('utf-16-le',errors='replace'),o2+2
    menu,off=rso(off); cls,off=rso(off); title,off=rso(off); font=None
    if style & 0x40:
        pts,weight,italic,charset=struct.unpack_from('<HhBB',blob,off); off+=6
        face,off=rso(off); font={"pt":pts,"weight":weight,"italic":italic,"charset":charset,"face":face}
    controls=[]
    for i in range(cItems):
        off=(off+3)&~3
        chelp,cex,cstyle,cx0,cy0,ccx,ccy,cid=struct.unpack_from('<IIIhhhhI',blob,off); off+=24
        ccls,off=rso(off); ctext,off=rso(off)
        extraCount,=struct.unpack_from('<H',blob,off); off+=2
        extraData=blob[off:off+extraCount]; off+=extraCount
        controls.append({"id":cid,"class":ccls,"text":ctext,"rect":[cx0,cy0,ccx,ccy],"style":hex(cstyle),"exstyle":hex(cex),"help":chelp,"extra":extraCount,"extra_hex":extraData.hex()})
    return {"exstyle":hex(exStyle),"style":hex(style),"rect":[x,y,cx,cy],"menu":menu,"class":cls,"title":title,"font":font,"items":controls,"cItems":cItems}

def parse_strings(blob):
    off=0; out=[]
    while off+2<=len(blob):
        ln,=struct.unpack_from('<H',blob,off); off+=2
        if ln==0: out.append("")
        else: out.append(blob[off:off+ln*2].decode('utf-16-le',errors='replace')); off+=ln*2
    return out

u32=ctypes.WinDLL('user32',use_last_error=True); k32=ctypes.WinDLL('kernel32',use_last_error=True)
k32.LoadLibraryExW.restype=ctypes.c_void_p; k32.LoadLibraryExW.argtypes=[ctypes.c_wchar_p,ctypes.c_void_p,ctypes.c_uint]
u32.LoadMenuW.restype=ctypes.c_void_p; u32.LoadMenuW.argtypes=[ctypes.c_void_p,ctypes.c_void_p]
u32.GetMenuItemCount.argtypes=[ctypes.c_void_p]; u32.GetMenuItemCount.restype=ctypes.c_int
u32.GetSubMenu.restype=ctypes.c_void_p; u32.GetSubMenu.argtypes=[ctypes.c_void_p,ctypes.c_int]
u32.GetMenuItemID.argtypes=[ctypes.c_void_p,ctypes.c_int]; u32.GetMenuItemID.restype=ctypes.c_uint
u32.GetMenuState.argtypes=[ctypes.c_void_p,ctypes.c_uint,ctypes.c_uint]; u32.GetMenuState.restype=ctypes.c_uint
u32.GetMenuStringW.argtypes=[ctypes.c_void_p,ctypes.c_uint,ctypes.c_wchar_p,ctypes.c_int,ctypes.c_uint]; u32.GetMenuStringW.restype=ctypes.c_int
hmod=k32.LoadLibraryExW(PATH,None,0x2); hmenu=u32.LoadMenuW(hmod,ctypes.c_void_p(9500))
def walk_menu(m,depth,acc):
    n=u32.GetMenuItemCount(m)
    for i in range(n):
        buf=ctypes.create_unicode_buffer(512); u32.GetMenuStringW(m,i,buf,512,0x400)
        st=u32.GetMenuState(m,i,0x400); sub=u32.GetSubMenu(m,i); mid=u32.GetMenuItemID(m,i)
        node={"depth":depth,"position":i,"id":mid,"state":hex(st),"text":buf.value,"submenu":[]}; acc.append(node)
        if sub: walk_menu(sub,depth+1,node["submenu"])
menu_tree=[]; walk_menu(hmenu,0,menu_tree)
menus={"9500":{"lang":1033,"offset":next(e["offset"] for e in res["4"] if str(e["id"])=="9500" and e["lang"]==1033),"tree":menu_tree}}
dialogs={}; strings={}; others={}
for typ,entries in res.items():
    for e in entries:
        blob=data[e["offset"]:e["offset"]+e["size"]]; rid=e["id"]
        if typ=="5":
            try:
                d=parse_dialog(blob); d.update({"lang":e["lang"],"offset":e["offset"],"size":e["size"]}); dialogs.setdefault(rid,[]).append(d)
            except Exception as ex:
                dialogs.setdefault(rid,[]).append({"error":repr(ex),"raw":blob[:64].hex(),"lang":e["lang"],"offset":e["offset"]})
        elif typ=="6":
            strings.setdefault(rid,[]).append({"lang":e["lang"],"offset":e["offset"],"size":e["size"],"strings":parse_strings(blob)})
        elif typ!="4":
            others.setdefault(typ,[]).append({"id":e["id"],"lang":e["lang"],"offset":e["offset"],"size":e["size"]})
json.dump({"info":info,"menus":menus,"dialogs":dialogs,"strings":strings,"other":others},open(OUT+r"\resources.json","w",encoding="utf-8"),indent=1,ensure_ascii=False)
with open(OUT+r"\summary.txt","w",encoding="utf-8") as f:
    f.write("SHA256 %s\nsize %d machine %s subsystem %d overlay %d dllchars %s\n"%(sha,len(data),info["machine"],info["subsystem"],info["overlay"],info["dllchars"]))
    f.write("IMPORTS: "+", ".join("%s(%d)"%(i["dll"],len(i["symbols"])) for i in info["imports"])+"\n")
    f.write("DELAY IMPORTS: "+", ".join("%s(%d)"%(i["dll"],len(i["symbols"])) for i in info["delay_imports"])+"\n")
    f.write("\n== MENU 9500 (lang 1033, offset 0x%x) ==\n"%menus["9500"]["offset"])
    def pm(nodes):
        for n in nodes:
            f.write("  "*n["depth"]+("%s id=0x%X(%d) state=%s text=%r"%(("POPUP" if n["submenu"] else ("SEP" if n["state"].endswith("803") else "ITEM")),n["id"],n["id"],n["state"],n["text"]))+"\n"); pm(n["submenu"])
    pm(menu_tree)
    f.write("\n== DIALOGS ==\n")
    for did in sorted(dialogs,key=lambda x:int(x)):
        for d in dialogs[did]:
            f.write("\nDIALOG %s lang=%s off=0x%x size=%d style=%s exstyle=%s rect=%s menu=%s class=%r title=%r font=%r items=%s\n"%(did,d.get("lang"),d.get("offset",0),d.get("size",0),d.get("style"),d.get("exstyle"),d.get("rect"),d.get("menu"),d.get("class"),d.get("title"),d.get("font"),d.get("cItems")))
            if "error" in d: f.write("  ERROR %s raw=%s\n"%(d["error"],d["raw"])); continue
            for c in d["items"]:
                f.write("  id=%-5s cls=%-12r rect=%-24s style=%-12s ex=%-10s extra=%-4s text=%r\n"%(c["id"],c["class"],c["rect"],c["style"],c["exstyle"],c["extra"],c["text"]))
    f.write("\n== STRINGS ==\n")
    for bid in sorted(strings,key=lambda x:int(x)):
        for s in strings[bid]:
            f.write("BLOCK %s lang=%s off=0x%x\n"%(bid,s["lang"],s["offset"]))
            for i,t in enumerate(s["strings"]):
                if t: f.write("  %d: %r\n"%(int(bid)*16+i,t))
print("OK",len(dialogs),[k for k in dialogs])
