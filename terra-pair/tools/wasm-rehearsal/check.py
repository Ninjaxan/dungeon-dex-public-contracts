# Independent check: solve the two-coin Curve invariant with high-precision bisection.
from decimal import Decimal as D, getcontext
getcontext().prec=60
F=lambda x,y,d,A: 2*A*(x+y)+d-2*A*d-d**3/(4*x*y)
def solve(f,lo,hi,up):
    for _ in range(220):
        m=(lo+hi)/2
        if (f(m)>0)==up: lo=m
        else: hi=m
    return lo
n_ok=0
for line in open('out.txt'):
    if line.startswith('SIM'):
        _,n,o,amt,r,pl,pt,got=line.split(); r=D(r); vl,vt=D(pl),D(pt)*r
        x,y,dx,ar=(vt,vl,D(amt)*r,D(1)) if o=='lst' else (vl,vt,D(amt),r)
        d=solve(lambda d:F(x,y,d,100),D(0),x+y,True); y2=solve(lambda v:F(x+dx,v,d,100),D(1),d*4,False)
        want=(y-y2)/ar*D('0.999'); print(n,o,'contract',got,'independent',round(want,2)); assert -8<D(got)-want<=D('0.01'); n_ok+=1
print('matched',n_ok); assert n_ok==4
