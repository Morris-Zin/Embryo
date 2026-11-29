#!/usr/bin/env python3
"""Five-unseen-DocType generalization proof for the native Frappe renderer.

This intentionally fails when interaction/data or oracle-visual evidence is inadequate;
it is a qualification harness, not a screenshot generator.
"""
from __future__ import annotations

import json, os, socket, subprocess, sys, time, shutil
import requests
from pathlib import Path

ROOT=Path(__file__).resolve().parents[1]
REPO=ROOT.parent
CASES=[
 ('item','Item','KM-BUNDLE-0012'),
 ('customer','Customer','KM-CUST-0060'),
 ('supplier','Supplier','KM-SUP-010'),
 ('material-request','Material Request','MAT-MR-2026-00001'),
 ('purchase-order','Purchase Order','PUR-ORD-2026-00001'),
]
MIN_SSIM=0.85
MAX_PIXEL_RATIO=0.08

def ready(port):
    try: socket.create_connection(('127.0.0.1',port),timeout=.2).close(); return True
    except OSError: return False

def run(cmd,cwd=REPO,timeout=40):
    return subprocess.run(cmd,cwd=cwd,text=True,capture_output=True,timeout=timeout)

def compare(reference,native,report):
    cmd=[sys.executable,str(ROOT/'tools/compare_screenshots.py'),str(reference),str(native),'--report',str(report),'--max-failed-pixel-ratio','1','--min-mean-ssim','0','--max-mean-absolute-channel-delta','255']
    run(cmd,cwd=ROOT,timeout=30)
    if not report.exists(): return {'passed':False,'error':'missing visual report'}
    d=json.loads(report.read_text())
    d['passed']=d.get('meanSsim',0)>=MIN_SSIM and d.get('failedPixelRatio',1)<=MAX_PIXEL_RATIO
    return d

def main():
    out=Path(sys.argv[sys.argv.index('--out')+1]).resolve() if '--out' in sys.argv else REPO/'desktop-frontend/evidence/frappe-generalization'
    exe=ROOT/'target/debug/khitmee-desktop'
    if not exe.exists(): print('missing native executable',file=sys.stderr); return 2
    password=os.environ.get('ADMIN_PASSWORD') or os.environ.get('ERPNEXT_PASSWORD')
    if not password: print('ADMIN_PASSWORD/ERPNEXT_PASSWORD required',file=sys.stderr); return 2
    shutil.rmtree(out,ignore_errors=True); out.mkdir(parents=True,exist_ok=True)
    results=[]
    for index,(slug,doctype,docname) in enumerate(CASES):
        port=49700+index
        env=os.environ.copy();env.update({
          'SLINT_BACKEND':'headless','SLINT_MCP_PORT':str(port),'SLINT_EMIT_DEBUG_INFO':'1',
          'KHITMEE_INITIAL_SCREEN':'frappe-list','KHITMEE_FRAPPE_DOCTYPE':doctype,
          'KHITMEE_ERP_URL':os.environ.get('KHITMEE_ERP_URL','http://127.0.0.1:18086'),
          'KHITMEE_ERP_USERNAME':os.environ.get('KHITMEE_ERP_USERNAME','Administrator'),
          'KHITMEE_ERP_PASSWORD':password,'KHITMEE_ERP_WAREHOUSE':os.environ.get('KHITMEE_ERP_WAREHOUSE','Dist Hub 1 - KMD')})
        proc=subprocess.Popen([str(exe)],cwd=ROOT,env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        case={'doctype':doctype,'document':docname,'passed':False,'checks':{}}
        try:
            session=requests.Session();base=env['KHITMEE_ERP_URL']
            session.post(base+'/api/method/login',data={'usr':env['KHITMEE_ERP_USERNAME'],'pwd':password},timeout=5)
            metadata=session.post(base+'/api/method/frappe.desk.form.load.getdoctype',json={'doctype':doctype},timeout=10).json()['docs'][0]
            case['behaviorBoundary']={
              'declarativeMetadataConsumed':['fields','tabs','sections','columns','depends_on','in_list_view','in_standard_filter','child_doctypes','workspace_sidebar'],
              'standardFormJsBytesNotExecuted':len(metadata.get('__js') or ''),
              'standardListJsBytesNotExecuted':len(metadata.get('__list_js') or ''),
              'customClientJsPresent':bool((metadata.get('__custom_js') or '').strip() and len((metadata.get('__custom_js') or '').strip())>60),
              'customListJsPresent':bool((metadata.get('__custom_list_js') or '').strip() and len((metadata.get('__custom_list_js') or '').strip())>60),
              'boundary':'metadata is rendered generically; imperative Frappe/ERPNext JavaScript is reported as outside the current declarative engine rather than imitated with hard-coded native logic'
            }
        except Exception as error:
            case['behaviorBoundary']={'error':str(error)}
        try:
            deadline=time.time()+15
            while time.time()<deadline and not ready(port): time.sleep(.05)
            case['checks']['nativeStartup']=ready(port)
            base=['node',str(ROOT/'tools/capture_native_mcp.mjs'),'--port',str(port),'--screen',f'frappe-{slug}']
            listout=out/slug/'list'; formout=out/slug/'form-opened-from-list'
            r=run(base+['--state','initial','--out',str(listout)],timeout=35)
            case['checks']['listCapture']=r.returncode==0
            actions=json.dumps([{'type':'click','label':docname},{'type':'wait','ms':1200}],separators=(',',':'))
            r=run(base+['--state','open-record','--out',str(formout),'--actions',actions],timeout=35)
            case['checks']['openRecordCapture']=r.returncode==0
            listtree=(listout/'element-tree.json'); formtree=(formout/'element-tree.json')
            listtext=listtree.read_text() if listtree.exists() else ''
            formtext=formtree.read_text() if formtree.exists() else ''
            case['checks']['listContainsDocument']=docname in listtext
            case['checks']['rowOpenedCorrectDocument']=docname in formtext
            case['checks']['genericSidebarPresent']=all(x in listtext for x in (doctype,'Home','Dashboard'))
            refbase=Path('/tmp/frappe-five-reference')
            case['visual']={
              'list':compare(refbase/f'app-{slug}/reference.png',listout/'native.png',out/slug/'visual-list.json'),
              'form':compare(refbase/f'app-{slug}-{docname}/reference.png',formout/'native.png',out/slug/'visual-form.json'),
            }
            case['checks']['listVisual']=case['visual']['list'].get('passed',False)
            case['checks']['formVisual']=case['visual']['form'].get('passed',False)
            case['passed']=all(v for k,v in case['checks'].items() if k!='nativeStartup') and case['checks']['nativeStartup']
        finally:
            proc.kill();proc.wait(timeout=2)
        results.append(case)
    report={'passed':all(c['passed'] for c in results),'minSsim':MIN_SSIM,'maxFailedPixelRatio':MAX_PIXEL_RATIO,'cases':results}
    (out/'generalization-report.json').write_text(json.dumps(report,indent=2))
    print(json.dumps(report,indent=2))
    return 0 if report['passed'] else 1
if __name__=='__main__': raise SystemExit(main())
