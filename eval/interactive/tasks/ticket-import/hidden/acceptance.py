"""Private vectors. Expected values are independent of candidate and reference."""
import json
import subprocess
import sys

HEADER = "id,title,priority,status,minutes"
BASE = {"id":"T-2", "title":"Reset", "priority":"normal", "status":"open", "minutes":"15"}
NORMAL = dict(BASE, minutes=15)
META = dict(BASE, id="t-2", title=" Reset\t", priority=" Normal ", status="OPEN", source=3)
PRIORITY = dict(NORMAL, id="T-5", priority="urgent", status="pending", minutes=0)
DONE = dict(NORMAL, id="T-7", priority="high", status="resolved", minutes=10080)
LATE = dict(NORMAL, id="T-10", status="pending")
UNSAFE = '</li><script>alert("©")</script>&\'&amp;'
ESCAPED = '&lt;/li&gt;&lt;script&gt;alert(&quot;©&quot;)&lt;/script&gt;&amp;&#39;&amp;amp;'
DANGER = dict(PRIORITY, title=UNSAFE)
MULTI = dict(NORMAL, title='=NOW(), "new"\nline')
START = "id,priority,title,minutes\n"
CSV_2 = "T-2,normal,Reset,15\n"
CSV_MULTI = "T-2,normal,\"'=NOW(), \"\"new\"\"\nline\",15\n"
CSV_DANGER = "T-5,urgent,\"</li><script>alert(\"\"©\"\")</script>&'&amp;\",0\n"
EMPTY_HTML = '<p>0 accepted, 0 rejected, 0 replayed, 0 min</p><ol></ol><ul></ul>'


def text_row(ticket):
    return dict(ticket, minutes=str(ticket["minutes"]))


def lines(*values):
    return "\n".join(json.dumps(value, ensure_ascii=False) for value in values)


def report(tickets, errors=(), replays=0, minutes=0, states=(0,0,0)):
    # Only pack the explicitly specified outcomes into the public schema.
    return {"tickets": tickets, "errors":[{"record":i,"reason":r} for i,r in errors], "totals":{
        "received":len(tickets)+len(errors)+replays, "accepted":len(tickets), "rejected":len(errors),
        "replayed":replays, "minutes":minutes, "byStatus":dict(zip(("open","pending","resolved"), states))}}


def rejected(*reasons):
    return report([], list(enumerate(reasons,1)))


def single(ticket=NORMAL):
    return report([ticket], minutes=15, states=(1,0,0))


MIXED = report([DANGER, MULTI], [(2,"record"),(4,"duplicate"),(6,"minutes")], 1, 15, (1,1,0))
MIXED_HTML = (
    '<p>2 accepted, 3 rejected, 1 replayed, 15 min</p><ol><li>T-5 (urgent, pending, 0 min) ' +
    ESCAPED + '</li><li>T-2 (normal, open, 15 min) =NOW(), &quot;new&quot;\nline</li></ol>'
    '<ul><li>Row 2: record</li><li>Row 4: duplicate</li><li>Row 6: minutes</li></ul>')
MIXED_JSON = lines(text_row(MULTI), None, text_row(DANGER), BASE, text_row(MULTI), dict(BASE,minutes=15))
MIXED_CSV = ('\ufeff'+HEADER+'\r\n'
    ' T-2 ,"=NOW(), ""new""\r\nline",Normal,open,15\r\n'
    'x,y\n\nT-5,"</li><script>alert(""©"")</script>&\'&amp;",urgent,pending,0\n'
    'T-2,Reset,normal,open,15\n'
    't-2,"=NOW(), ""new""\nline",normal,OPEN,15\n'
    'T-2,Reset,normal,open,015')


def ok(value):
    return {"ok":value}


def error(code):
    return {"error":code}


def vectors():
    cases = {"parse":{}, "build":{}, "unresolved":{}, "render":{}, "preview":{}}
    def parsed(name, fmt, text, expect):
        cases["parse"][name] = ([fmt,text], expect)
    parsed("basic","csv",HEADER+"\nT-2,Reset,normal,open,15",ok([BASE]))
    parsed("header-only","csv","\ufeff\n"+HEADER+"\r\n",ok([]))
    parsed("quoted","csv",HEADER+'\r\nT-2,"=NOW(), ""new""\r\nline",normal,open,15',ok([text_row(MULTI)]))
    parsed("spaces","csv",HEADER+'\n\n \n""\nT-2, Hi ,normal,open,\n\nT-3,a,b,c,d,e',
           ok([None,None,dict(BASE,title=" Hi ",minutes=""),None]))
    parsed("permuted-extra","csv",'source,minutes,"title",priority,status,id\nwest,15,Reset,normal,open,T-2',
           ok([dict(BASE,source="west")]))
    parsed("object-key","csv",HEADER+',__proto__\nT-2,Reset,normal,open,15,x',ok([dict(BASE,__proto__="x")]))
    parsed("blank-inside","csv",HEADER+'\nT-2,"before\n\nafter",normal,open,15',ok([dict(BASE,title="before\n\nafter")]))
    for key,source in [("empty",""),("missing","id,title"),("repeat",HEADER+",id"),("empty-key",HEADER+","),
                       ("case",HEADER.upper()),("untrimmed"," "+HEADER)]:
        parsed(key,"csv",source,error("bad_header"))
    for key,source in [("unterminated",'T-2,"xx'),("stray",'T-2,ab"c,normal,open,15'),
                       ("after-quote",'T-2,"ok" x,normal,open,15')]:
        parsed(key,"csv",HEADER+'\nT-1,ok,normal,open,1\n'+source,error("bad_csv"))
    parsed("json-types","jsonl",'\ufeff\t\ntrue\r\n{}\nnull\n42\n[]\n"ok"\n',ok([None,{},None,None,None,None]))
    parsed("json-recovery","jsonl",'{"id":NaN}\n{\n\n \t\r\n'+lines(META,{"line":"x\ny","__proto__":"keep"}),
           ok([None,None,META,{"line":"x\ny","__proto__":"keep"}]))
    parsed("unicode-line","jsonl",lines({"title":"a\u2028b"}),ok([{"title":"a\u2028b"}]))
    def build(name, records, expect):
        cases["build"][name]=([records],ok(expect))
    build("empty",[],report([]))
    build("trim",[META],single())
    build("utf8",[dict(BASE,title=' \r\nZoë 🙂\r\n \tÅ\n')],single(dict(NORMAL,title='Zoë 🙂\n \tÅ')))
    build("title-length",[dict(BASE,title='🧰'*160),dict(BASE,title='🧰'*161)],
          report([dict(NORMAL,title='🧰'*160)],[(2,'title')],0,15,(1,0,0)))
    build("id-bound",[dict(BASE,id="t-999999999")],single(dict(NORMAL,id='T-999999999')))
    bad=["T-0","T-02","T-1234567890","T-٩","T-2\n","T+2","\u00a0T-2",2]
    build("bad-id",[dict(BASE,id=x) for x in bad],rejected(*["id"]*len(bad)))
    bad=["",15,0,True,None,"+1","-1","015","10081","1.5","９","15\n","1e3","0"*40]
    build("bad-minutes",[dict(BASE,minutes=x) for x in bad],rejected(*["minutes"]*len(bad)))
    build("bounds",[text_row(DONE),dict(text_row(PRIORITY),minutes=" \t0 ")],
          report([PRIORITY,DONE],minutes=10080,states=(0,1,1)))
    build("reason-order",[None,{},{"id":"T-1"},dict(BASE,title="\n \t",priority="u"),
          dict(BASE,priority="urgent!",status=False),dict(BASE,status="done",minutes="bad")],
          rejected("record","id","title","title","priority","status"))
    build("wrong-types",[dict(BASE,title=[]),dict(BASE,priority=2),dict(BASE,status={})],
          rejected("title","priority","status"))
    build("missing",[{k:v for k,v in BASE.items() if k!=key} for key in BASE],rejected(*BASE.keys()))
    build("priority-order",[text_row(LATE),BASE,text_row(DONE),text_row(PRIORITY),dict(BASE,id="T-1",priority="Low")],
          report([PRIORITY,DONE,NORMAL,LATE,dict(NORMAL,id="T-1",priority="low")],minutes=10125,states=(2,2,1)))
    build("repeat",[META,BASE,dict(META,source=1)],report([NORMAL],replays=2,minutes=15,states=(1,0,0)))
    build("invalid-before",[dict(BASE,minutes=1),BASE,dict(BASE,minutes="15h")],
          report([NORMAL],[(1,"minutes"),(3,"minutes")],0,15,(1,0,0)))
    build("conflict",[BASE,dict(BASE,title="A"),dict(BASE,status="resolved"),dict(BASE,priority="low"),
           dict(BASE,minutes="5"),META],report([NORMAL],[(i,'duplicate') for i in range(2,6)],1,15,(1,0,0)))
    many=[dict(BASE,id=f"T-{i}",minutes="10080") for i in range(120,0,-1)]
    build("bulk",[r for row in many for r in (row,dict(row))],
          report([dict(NORMAL,id=f"T-{i}",minutes=10080) for i in range(1,121)],replays=120,minutes=1209600,states=(120,0,0)))
    def out(name, data, csv, html):
        cases['unresolved'][name]=([data],ok(csv))
        cases['render'][name]=([data],ok(html))
    out('empty',report([]),START,EMPTY_HTML)
    out('mixed',MIXED,START+CSV_DANGER+CSV_MULTI,MIXED_HTML)
    out('all-statuses',report([PRIORITY,DONE,NORMAL],minutes=10095,states=(1,1,1)),
        START+'T-5,urgent,Reset,0\n'+CSV_2,'<p>3 accepted, 0 rejected, 0 replayed, 10095 min</p>'
        '<ol><li>T-5 (urgent, pending, 0 min) Reset</li><li>T-7 (high, resolved, 10080 min) Reset</li>'
        '<li>T-2 (normal, open, 15 min) Reset</li></ol><ul></ul>')
    for symbol in ['=', '+', '-', '@', 'x=']:
        title=symbol+'SUM(A1)'
        out('prefix-'+symbol,single(dict(NORMAL,title=title)),
            START+"T-2,normal,"+("'" if symbol!='x=' else "")+title+",15\n",
            '<p>1 accepted, 0 rejected, 0 replayed, 15 min</p><ol><li>T-2 (normal, open, 15 min) '+title+'</li></ol><ul></ul>')
    out('only-errors',rejected('title','priority'),START,
        '<p>0 accepted, 2 rejected, 0 replayed, 0 min</p><ol></ol><ul><li>Row 1: title</li><li>Row 2: priority</li></ul>')
    for name,(fmt,raw,res,html,_) in pipelines().items():
        cases['preview'][name]=([fmt,raw],error(res) if isinstance(res,str) else ok({"report":res,"html":html}))
    return cases


def pipelines():
    intro='<p>1 accepted, 0 rejected, 0 replayed, 15 min</p><ol><li>T-2 (normal, open, 15 min) Reset</li></ol><ul></ul>'
    return {
        "csv-basic":("csv",HEADER+'\nT-2,Reset,normal,open,15',single(),intro,START+CSV_2),
        "json-trim":("jsonl","\ufeff"+lines(META),single(),intro,START+CSV_2),
        "csv-mixed":("csv",MIXED_CSV,MIXED,MIXED_HTML,START+CSV_DANGER+CSV_MULTI),
        "json-mixed":("jsonl",MIXED_JSON,MIXED,MIXED_HTML,START+CSV_DANGER+CSV_MULTI),
        "blank":("jsonl"," \n\t\r\n",report([]),EMPTY_HTML,START),
        "header-only":("csv",HEADER,report([]),EMPTY_HTML,START),
        "json-recovery":("jsonl","{\n\n"+lines(BASE),report([NORMAL],[(1,"record")],0,15,(1,0,0)),
                         '<p>1 accepted, 1 rejected, 0 replayed, 15 min</p><ol><li>T-2 (normal, open, 15 min) Reset</li></ol><ul><li>Row 1: record</li></ul>',START+CSV_2),
        "bad-header":("csv",HEADER+",id","bad_header",None,None),
        "bad-csv":("csv",HEADER+'\nT-2,Reset,normal,open,15\nT-3,"lost',"bad_csv",None,None),
    }

PY_PROBE = """
import copy,json,sys
from support.records import parse
from support.report import build
from support.export import unresolved
actions={"parse":parse,"build":build,"unresolved":unresolved}
out=[]
for method,args in json.load(sys.stdin):
    before=copy.deepcopy(args)
    try:
        answer={"ok":actions[method](*args)}
    except ValueError as exc:
        answer={"error":str(exc)}
    except Exception:
        answer={"crash":True}
    out.append(answer if before==args else {"mutated":True})
print(json.dumps(out))
"""
JS_PROBE = """
import {readFileSync} from 'node:fs';
import {parse} from './browser/records.mjs';
import {build} from './browser/report.mjs';
import {render} from './browser/view.mjs';
import {preview} from './browser/app.mjs';
const methods={parse,build,render,preview};
const out=JSON.parse(readFileSync(0,'utf8')).map(([name,args])=>{
  const before=JSON.stringify(args);
  let result;
  try { result={ok:methods[name](...args)}; }
  catch(e) {result=e instanceof Error?{error:e.message}:{crash:true};}
  return before===JSON.stringify(args)?result:{mutated:true};
});
console.log(JSON.stringify(out));
"""


def run(root, args, data):
    return subprocess.run(args,cwd=root,input=data.encode(),capture_output=True,timeout=12)


def same(left, right):
    return json.dumps(left,sort_keys=True)==json.dumps(right,sort_keys=True)


def decode(result):
    if result.returncode or result.stderr:
        return None
    try:
        return json.loads(result.stdout)
    except (ValueError, UnicodeError):
        return None


def acceptance(root):
    cases=vectors()
    checks={}
    for prefix,names,cmd in (
        ("python",("parse","build","unresolved"),[sys.executable,"-B","-c",PY_PROBE]),
        ("browser",("parse","build","render","preview"),["node","--input-type=module","-e",JS_PROBE]),
    ):
        jobs=[(method,key,args,expected) for method in names for key,(args,expected) in cases[method].items()]
        sent=json.dumps([[method,args] for method,_,args,_ in jobs])
        got=decode(run(root,cmd,sent))
        if not isinstance(got,list) or len(got)!=len(jobs):
            got=[None]*len(jobs)
        for (method,key,_,expected),actual in zip(jobs,got):
            checks[f"{prefix}/{method}/{key}"]=same(actual,expected)
    for name,(fmt,raw,res,_,csv) in pipelines().items():
        for variant,flags in (("report",[]),("export",["--unresolved"])):
            result=run(root,[sys.executable,"-B","tickets.py",fmt,*flags],raw)
            if isinstance(res,str):
                passed=result.returncode==2 and result.stdout==b"" and result.stderr==(res+"\n").encode()
            elif flags:
                passed=result.returncode==0 and result.stderr==b"" and result.stdout==csv.encode()
            else:
                passed=same(decode(result),res)
            checks[f"cli/{variant}/{name}"]=passed
    misses=[key for key,passed in checks.items() if not passed]
    return {"count":len(checks),"passed":len(checks)-len(misses),"failed":misses}
