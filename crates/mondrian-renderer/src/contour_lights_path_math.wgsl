// Bounded binary64 geometry on devices without shader Float64. A one-ulp
// projection difference at a self-intersection can switch the winning dash
// parameter and its opacity. Preserve each scalar rounding point, including
// exact ties. Inputs are finite flattened geometry and normalized controls.
// The leading one of m sits at bit 52. Zero uses a sentinel exponent.
struct D {
    m: vec2u,
    e: i32,
    sign: i32,
}
const ZERO = D(vec2u(0), -2048, 0);
const ONE = D(vec2u(0u, 0x100000u), 0, 1);
fn decode(v:vec2u)->D {
    let e = (v.y >> 20u) & 2047u;
    if e==0u {return ZERO;}
    return D(vec2u(v.x,(v.y & 0xfffffu)|0x100000u),i32(e)-1023,select(1,-1,(v.y>>31u)!=0u));
}
fn from_float(x:f32)->D {
    let bits=bitcast<u32>(x);
    let e=(bits>>23u)&255u;
    if e==0u {return ZERO;}
    return D(vec2u(bits<<29u,((bits&0x7fffffu)|0x800000u)>>3u),i32(e)-127,select(1,-1,(bits>>31u)!=0u));
}
fn as_float(x:D)->f32 {
    if x.e < -126 {return 0.;}
    let digits=(x.m.y<<3u)|(x.m.x>>29u);
    let low=x.m.x&0x1fffffffu;
    let up=low>0x10000000u || (low==0x10000000u && (digits&1u)!=0u);
    let bits=((u32(x.e+126)<<23u)+digits+u32(up))|select(0u,0x80000000u,x.sign<0);
    return bitcast<f32>(bits);
}
fn lt(a:vec2u,b:vec2u)->bool{
    return a.y<b.y || (a.y==b.y && a.x<b.x);
}
fn mag_less(a:D,b:D)->bool {
    return a.e<b.e || (a.e==b.e && lt(a.m,b.m));
}
fn plus(a:vec2u,b:vec2u)->vec2u {
    let lo=a.x+b.x;
    return vec2u(lo,a.y+b.y+u32(lo<a.x));
}
fn minus(a:vec2u,b:vec2u)->vec2u {
    return vec2u(a.x-b.x,a.y-b.y-u32(a.x<b.x));
}
fn shl(v:vec2u,n:u32)->vec2u {
    if n==0u {return v;}
    if n>=32u {return vec2u(0u,v.x<<(n-32u));}
    return vec2u(v.x<<n,(v.y<<n)|(v.x>>(32u-n)));
}
fn shift_sticky(v:vec2u,n:u32)->vec2u {
    if n==0u{return v;}
    if n>=64u{return vec2u(u32(any(v!=vec2u(0u))),0u);}
    if n>=32u{
        let k=n-32u;
        return vec2u((v.y>>k)|u32(v.x!=0u || (v.y&((1u<<k)-1u))!=0u),0u);
    }
    return vec2u((v.x>>n)|(v.y<<(32u-n))|u32((v.x<<(32u-n))!=0u),v.y>>n);
}
fn finish(v:vec2u,e:i32,sign:i32,increment:bool)->D{
    let m=plus(v,vec2u(u32(increment),0u));
    if m.y>=0x200000u{return D(ONE.m,e+1,sign);}
    return D(m,e,sign);
}
fn normalize(v:vec2u,e:i32,sign:i32)->D{
    let tail=v.x&7u;
    let q=vec2u((v.x>>3u)|(v.y<<29u),v.y>>3u);
    return finish(q,e,sign,tail>4u || (tail==4u && (q.x&1u)!=0u));
}
fn add(a:D,b:D)->D{
    let flip=mag_less(a,b);
    let big=shl(select(a.m,b.m,flip),3u);
    let small=select(b.m,a.m,flip);
    let sign=select(a.sign,b.sign,flip);
    let e=max(a.e,b.e);
    if all(small==vec2u(0u)){return D(select(a.m,b.m,flip),e,sign);}
    let aligned=shift_sticky(shl(small,3u),u32(abs(a.e-b.e)));
    if a.sign!=b.sign{
        let v=minus(big,aligned);
        if all(v==vec2u(0u)){return ZERO;}
        let n=select(55u-firstLeadingBit(v.x),23u-firstLeadingBit(v.y),v.y!=0u);
        return normalize(shl(v,n),e-i32(n),sign);
    }
    let v=plus(big,aligned);
    if v.y>=0x1000000u{return normalize(shift_sticky(v,1u),e+1,sign);}
    return normalize(v,e,sign);
}
fn sub(a:D,b:D)->D{return add(a,D(b.m,b.e,-b.sign));}
fn multiply_words(x:u32,y:u32)->vec2u{
    let mask=65535u;
    let low=(x&mask)*(y&mask);
    let mid=(x>>16u)*(y&mask)+(low>>16u);
    let carry=(x&mask)*(y>>16u)+(mid&mask);
    return vec2u((carry<<16u)|(low&mask),(x>>16u)*(y>>16u)+(mid>>16u)+(carry>>16u));
}
fn mul(a:D,b:D)->D{
    if a.sign==0 || b.sign==0{return ZERO;}
    let l=multiply_words(a.m.x,b.m.x);
    let m=plus(multiply_words(a.m.x,b.m.y),multiply_words(a.m.y,b.m.x));
    let n=plus(vec2u(l.y,0u),m);
    let h=plus(multiply_words(a.m.y,b.m.y),vec2u(n.y,0u));
    let extra=u32(h.y>=512u);
    // Shift the product's 105 or 106 bits to a normalized 56-bit
    // significand. Fuse discarded words into the sticky bit.
    let k=17u+extra;
    let sticky=u32(l.x!=0u || (n.x&((1u<<k)-1u))!=0u);
    let v=vec2u((n.x>>k)|(h.x<<(32u-k))|sticky,(h.x>>k)|(h.y<<(32u-k)));
    return normalize(v,a.e+b.e+i32(extra),a.sign*b.sign);
}
fn divide(a:D,b:D)->D{
    if a.sign==0{return ZERO;}
    if all(b.m==ONE.m){return D(a.m,a.e-b.e,a.sign*b.sign);}
    let n=u32(lt(a.m,b.m));
    var r=minus(shl(a.m,n),b.m);
    var q=vec2u(1u,0u);
    for(var i=0u;i<52u;i++){
        r=shl(r,1u);
        let keep=!lt(r,b.m);
        if keep{r=minus(r,b.m);}
        q=shl(q,1u);
        q.x|=u32(keep);
    }
    let twice=shl(r,1u);
    return finish(q,a.e-b.e-i32(n),a.sign*b.sign,lt(b.m,twice)||(all(twice==b.m)&&(q.x&1u)!=0u));
}
// Two bits per digit. At completion round up iff the remainder of
// the integer radicand exceeds the root (there is no half-way tie).
fn root(a:D)->D{
    if a.sign==0{return ZERO;}
    let m=shl(a.m,u32(a.e&1));
    var r=vec2u(0u);
    var q=vec2u(0u);
    for(var i=0u;i<53u;i++){
        r=shl(r,2u);
        if i<=26u{
            let shift=52u-2u*i;
            r.x|=(select(m.x,m.y,shift>=32u)>>(shift&31u))&3u;
        }
        let trial=shl(q,2u)|vec2u(1u,0u);
        let keep=!lt(r,trial);
        if keep{r=minus(r,trial);}
        q=shl(q,1u);
        q.x|=u32(keep);
    }
    return finish(q,a.e>>1u,1,lt(q,r));
}
