//! Resolve competing *observed* glyphs into physically ordered rows. No text
//! model or word list is involved. Keep ties so that an uncertain reading
//! can block its statement without hiding independently witnessed neighbours.

#[derive(Copy,Clone,Debug,PartialEq,Eq)]
struct Interval {
    left:i32, right:i32,
    area:u32, anchor:bool,
}
#[derive(Debug,PartialEq,Eq)]
struct Chosen {
    index:usize,
    /// Another optimal, incompatible segmentation covers this interval.
    /// A spelling must never be exported solely by breaking that tie.
    contested:bool,
}
fn score(h:Interval)->u64{u64::from(h.area).pow(2)+15*u64::from(h.anchor)}
fn select_disjoint(hits:&[Interval])->Vec<Chosen>{
    let mut ids:Vec<_>=(0..hits.len()).filter(|&i|hits[i].right>hits[i].left && hits[i].area>0).collect();
    ids.sort_by_key(|&i|(hits[i].right,hits[i].left,i));
    let len=ids.len();
    let mut left_dp=vec![0u64;len+1]; let mut left_of=vec![0usize;len];
    for (k,&i) in ids.iter().enumerate(){
        let h=hits[i];let j=ids[..k].partition_point(|&i|hits[i].right<=h.left);
        left_of[k]=j;
        left_dp[k+1]=left_dp[k].max(left_dp[j]+score(h));
    }
    let mut selected=Vec::new();
    let mut k=len;
    while k>0 {
        let j=k-1;
        if left_dp[k]>left_dp[j]{selected.push(ids[j]); k=left_of[j];}
        else{k=j}
    }
    selected.reverse();
    // Find *all* optimal intervals without enumerating optimal segmentations.
    // An equal-scoring alternative only taints the overlapping chosen span.
    let mut starts=ids.clone();
    starts.sort_by_key(|&i|(hits[i].left,hits[i].right,i));
    let mut right_dp=vec![0u64;len+1];
    for i in (0..len).rev(){
        let h=hits[starts[i]];
        let next=starts.partition_point(|&j|hits[j].left<h.right);
        right_dp[i]=right_dp[i+1].max(score(h)+right_dp[next]);
    }
    let mut chosen_flags=vec![false;hits.len()];
    for &id in &selected{chosen_flags[id]=true;}
    let mut disputed=vec![false;selected.len()];
    for (k,&i) in ids.iter().enumerate(){
        if chosen_flags[i]{continue;}
        let h=hits[i]; let right_of=starts.partition_point(|&j|hits[j].left<h.right);
        if left_dp[left_of[k]]+score(h)+right_dp[right_of]!=left_dp[len]{continue;}
        let start=selected.partition_point(|&j|hits[j].right<=h.left);
        for pos in start..selected.len() {
            let other=hits[selected[pos]];
            if other.left>=h.right{break;}
            disputed[pos]=true;
        }
    }
    selected.into_iter().zip(disputed).map(|(index,contested)|Chosen{index,contested}).collect()
}

/// Project a source face variant to its measurable origin, advance and weight;
/// there is no canonical spelling without the observed mask and the rival
/// variants from the same source pixels. This DP retains the index of every
/// equal best spelling at each position, not just one arbitrary reading.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Reading {ch:char, face:u8, bold:bool, bearing:i32, advance:i32}
#[derive(Debug,PartialEq,Eq)]
struct Path {primary:Vec<usize>, rivals:Vec<Vec<usize>>}
fn transition(left:i32,right:i32,prev:Reading,next:Reading)->i64{
    let gap=i64::from(right)-i64::from(next.bearing)-i64::from(left)+i64::from(prev.bearing)-i64::from(prev.advance);
    gap.abs().min(6)+2*i64::from(prev.face!=next.face)+4*i64::from(prev.bold!=next.bold)
}
fn best_readings(seq:&[(i32,Vec<Reading>)])->Option<Path>{
    if seq.is_empty() || seq.iter().any(|(_,r)|r.is_empty()) {return None;}
    let mut costs:Vec<Vec<i64>>=Vec::with_capacity(seq.len());
    let mut prev:Vec<Vec<usize>>=Vec::with_capacity(seq.len());
    costs.push(vec![0;seq[0].1.len()]);prev.push(vec![]);
    for i in 1..seq.len(){
        let (x,ref a)=seq[i-1];let (y,ref b)=seq[i];
        let mut local=Vec::with_capacity(b.len());let mut from=Vec::with_capacity(b.len());
        for &v in b{
            let (c,j)=a.iter().enumerate().map(|(j,&p)|(costs[i-1][j]+transition(x,y,p,v),j)).min()?;
            local.push(c);from.push(j);
        }
        costs.push(local);prev.push(from);
    }
    let last=seq.len()-1;
    let (&min_cost,mut index)=costs[last].iter().enumerate().map(|(j,c)|(c,j)).min()?;
    let mut primary=vec![0;seq.len()];
    for i in (0..=last).rev() {
        primary[i]=index;
        if i>0{ index=prev[i][index];}
    }
    let mut rivals:Vec<Vec<usize>>=vec![vec![];seq.len()];
    let mut tails=vec![0i64;seq[last].1.len()];
    for i in (0..=last).rev(){
        rivals[i]=(0..tails.len()).filter(|&j|costs[i][j]+tails[j]==min_cost).collect();
        if i>0 {
            let (x,ref a)=seq[i-1];let (y,ref b)=seq[i];
            tails=a.iter().map(|&p|b.iter().enumerate().map(|(k,&v)|tails[k]+transition(x,y,p,v)).min().unwrap()).collect();
        }
    }
    Some(Path{primary,rivals})
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn detailed_observation_beats_intersecting_fragments(){
        let h=|l,r,a|Interval{left:l,right:r,area:a,anchor:true};
        assert_eq!(select_disjoint(&[h(1,5,9),h(1,3,4),h(3,5,5),h(5,8,6)]),
            vec![Chosen{index:0,contested:false},Chosen{index:3,contested:false}]);
    }
    #[test]
    fn ties_mark_only_the_affected_span_never_a_nearby_option(){
        let h=|l,r|Interval{left:l,right:r,area:5,anchor:true};
        let s=select_disjoint(&[h(0,4),h(1,5),h(12,16)]);
        assert_eq!(s,vec![Chosen{index:0,contested:true},Chosen{index:2,contested:false}]);
    }
    #[test]
    fn selected_face_bearing_and_advance_use_the_following_observation(){
        let v=|ch,face,advance|Reading{ch,face,bold:false,bearing:0,advance};
        let seq=vec![(2,vec![v('A',0,4),v('Ａ',1,8)]),(10,vec![v('字',1,8)])];
        assert_eq!(best_readings(&seq),Some(Path{primary:vec![1,0],rivals:vec![vec![1],vec![0]]}));
    }
    #[test]
    fn identical_ink_spacing_and_face_do_not_decide_zero_vs_letter(){
        let v=|ch|Reading{ch,face:0,bold:false,bearing:0,advance:6};
        let seq=vec![(12,vec![v('０'),v('Ｏ')]),(18,vec![v('字')])];
        assert_eq!(best_readings(&seq).unwrap().rivals,vec![vec![0,1],vec![0]]);
    }
}
