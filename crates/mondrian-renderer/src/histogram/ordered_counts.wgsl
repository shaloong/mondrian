// Whole-bin and scene decisions are discontinuous. Keep the scalar binary64
// rounding rules on devices that expose only Float32. These helpers cover
// positive, finite, bounded counts and scores, not arbitrary real arithmetic.
fn hist_product(a:u32,b:u32)->vec2u{
    let mask=65535u;
    let low=(a&mask)*(b&mask);
    let mid=(a>>16u)*(b&mask)+(low>>16u);
    let carry=(a&mask)*(b>>16u)+(mid&mask);
    return vec2u((carry<<16u)|(low&mask),(a>>16u)*(b>>16u)+(mid>>16u)+(carry>>16u));
}

// The host has already rounded trim / 100 to binary64. Multiply its 53-bit
// significand by the eligible count exactly, then ceil the rounded product.
// At an integer boundary the tie goes to the integer (its low bit is zero).
fn hist_target(fraction:vec2u,count:u32)->u32 {
    let exponent=fraction.y>>20u;
    // Even with the largest pooled u32 count, a fraction below 2^-32
    // cannot have a ceil greater than one.
    if count==0u || exponent<991u {return 1u;}
    let shift=1075u-exponent;
    let low=hist_product(fraction.x,count);
    let high=hist_product((fraction.y&0xfffffu)|0x100000u,count);
    let middle=low.y+high.x;
    let top=high.y+u32(middle<low.y);
    var whole=0u;
    var remainder=false;
    if shift<64u {
        whole=(middle>>(shift-32u))|(top<<(64u-shift));
        remainder=(middle&((1u<<(shift-32u))-1u))!=0u;
    }else{
        whole=top>>(shift-64u);
        remainder=middle!=0u || (top&((1u<<(shift-64u))-1u))!=0u;
    }
    if whole==0u{return 1u;}
    let half_bit=firstLeadingBit(whole)+shift-53u;
    return whole+u32(remainder || low.x>(1u<<half_bit));
}

// A normalized CDF term has the leading bit at 55 and three guard bits.
// Zero has an exponent below every positive input or difference.
struct Cdf {
    m:vec2u,
    e:i32,
}
const ZERO_CDF=Cdf(vec2u(0u),-256);

fn left64(v:vec2u,n:u32)->vec2u {
    if n==0u {return v;}
    if n>=32u {return vec2u(0u,v.x<<(n-32u));}
    return vec2u(v.x<<n,(v.y<<n)|(v.x>>(32u-n)));
}

fn right_sticky(v:vec2u,n:u32)->vec2u {
    if n==0u {return v;}
    if n>=64u {return vec2u(u32(any(v!=vec2u(0u))),0u);}
    if n>=32u {
        let k=n-32u;
        return vec2u((v.y>>k)|u32(v.x!=0u || (v.y&((1u<<k)-1u))!=0u),0u);
    }
    let sticky=u32((v.x<<(32u-n))!=0u);
    return vec2u((v.x>>n)|(v.y<<(32u-n))|sticky,v.y>>n);
}

fn rounded_cdf(v:vec2u,exponent:i32)->Cdf {
    var m=v;
    let tail=m.x&7u;
    if tail>4u || (tail==4u && (m.x&8u)!=0u){
        m.x+=8u;
        m.y+=u32(m.x<8u);
    }
    m.x&=0xfffffff8u;
    if m.y>=0x1000000u {return Cdf(vec2u(0u,0x800000u),exponent+1);}
    return Cdf(m,exponent);
}

fn cdf_fraction(n:u32,d:u32)->Cdf {
    if n==0u {return ZERO_CDF;}
    var shift=firstLeadingBit(d)-firstLeadingBit(n);
    if (n<<shift)<d {shift++;}
    var residual=(n<<shift)-d;
    var q=vec2u(1u,0u);
    // The count limit ensures the doubled residual always fits in u32.
    for(var i=0u;i<52u;i++){
        residual*=2u;
        let take=residual>=d;
        if take {residual-=d;}
        q=vec2u((q.x<<1u)|u32(take),(q.y<<1u)|(q.x>>31u));
    }
    var m=left64(q,3u);
    m.x|=select(0u,select(4u,5u,residual*2u>d),residual*2u>=d);
    return rounded_cdf(m,-i32(shift));
}

fn cdf_less(a:Cdf,b:Cdf)->bool{
    return a.e<b.e || (a.e==b.e && (a.m.y<b.m.y || (a.m.y==b.m.y && a.m.x<b.m.x)));
}

// Positive addition or absolute difference, rounded once per scalar step.
fn cdf_combine(a:Cdf,b:Cdf,difference:bool)->Cdf {
    let flip=cdf_less(a,b);
    let larger=select(a.m,b.m,flip);
    let smaller=select(b.m,a.m,flip);
    let e=max(a.e,b.e);
    if all(smaller==vec2u(0u)){return Cdf(larger,e);}
    let aligned=right_sticky(smaller,u32(abs(a.e-b.e)));
    if difference {
        let d=vec2u(larger.x-aligned.x,larger.y-aligned.y-u32(larger.x<aligned.x));
        if all(d==vec2u(0u)){return ZERO_CDF;}
        let shift=select(55u-firstLeadingBit(d.x),23u-firstLeadingBit(d.y),d.y!=0u);
        return rounded_cdf(left64(d,shift),e-i32(shift));
    }
    let lo=larger.x+aligned.x;
    let total=vec2u(lo,larger.y+aligned.y+u32(lo<larger.x));
    if total.y>=0x1000000u {return rounded_cdf(right_sticky(total,1u),e+1);}
    return rounded_cdf(total,e);
}

fn cdf_threshold(bits:vec2u)->Cdf {
    return Cdf(left64(vec2u(bits.x,(bits.y&0xfffffu)|0x100000u),3u),i32(bits.y>>20u)-1023);
}
