//! Two-finger scroll remains engaged until all contacts lift. The narrow P8 can
//! merge two contacts into one while moving. Rebase at every identity/count
//! change, then use relative XY for a merged contact and centroid XY for two.
//! Accumulation uses twice the native coordinate scale in both cases.
#[derive(Default)]
pub struct Scroll {
    engaged: bool,
    mask: u8,
    last: [i32; 2],
    remainder: [i32; 2],
}
impl Scroll {
    pub fn clear(&mut self) { *self=Self::default(); }
    pub fn active(&self) -> bool { self.engaged }
    pub fn update(&mut self, raw: &[u8;36], xmax:u16, ymax:u16, divisor:[i32;2], invert:[bool;2]) -> [i16;2] {
        let word=|i|u16::from_le_bytes([raw[i],raw[i+1]]);
        let flags=word(14);
        let count=flags&15;
        if count==0 || count>2 || flags&0xe0!=0 || word(12)&0x90!=0 {
            self.clear();return [0;2];
        }
        if count==1 && !self.engaged {return [0;2];}
        let mut mask=0u8;let mut sum=[0i32;2];
        for i in 0..3 {
            let point=[word(16+8*i),word(18+8*i)];
            if point[0]<=xmax && point[1]<=ymax {
                if flags&(1<<(8+i))==0 {self.clear();return [0;2];}
                mask|=1<<i;
                sum[0]+=i32::from(point[0]);sum[1]+=i32::from(point[1]);
            }
        }
        if mask.count_ones()!=u32::from(count) {self.clear();return [0;2];}
        if count==2 {self.engaged=true;}
        let mut out=[0;2];
        if mask==self.mask {
            // Match the existing single-finger transform: native +Y becomes -Y.
            for axis in 0..2 {
                if divisor[axis]>0 {
                    let delta=if count==2 {sum[axis]-self.last[axis]}
                        else {2*i32::from(word(axis*2) as i16)};
                    let delta=delta*if axis==1 {-1} else {1};
                    self.remainder[axis]+=delta;
                    let div=divisor[axis]*2;
                    let value=(self.remainder[axis]/div).clamp(-32767,32767) as i16;
                    out[axis]=if invert[axis] {-value} else {value};
                    self.remainder[axis]%=div;
                } else { self.remainder[axis]=0; }
            }
        } else if self.mask.count_ones()==u32::from(count) || self.mask&mask==0 {
            // A replaced identity starts a new baseline. For 2↔1 merges sharing
            // an identity, preserve sub-step motion but never compare centroids.
            self.remainder=[0;2];
        }
        self.mask=mask;self.last=sum;out
    }
}

#[cfg(test)] mod tests {
    use super::*;
    fn frame(points:&[(usize,u16,u16)]) -> [u8;36] {
        let mut f=[0;36];let mut flags=points.len() as u16;
        for i in 0..3 {f[16+i*8..20+i*8].fill(255);}
        for &(i,x,y) in points {flags|=1<<(8+i);f[16+i*8..18+i*8].copy_from_slice(&x.to_le_bytes());f[18+i*8..20+i*8].copy_from_slice(&y.to_le_bytes());}
        f[14..16].copy_from_slice(&flags.to_le_bytes());f
    }
    #[test] fn centroid_fraction_direction_and_independent_axes() {
        for mask in 0..4 {
            let mut s=Scroll::default();let invert=[mask&1!=0,mask&2!=0];
            assert_eq!(s.update(&frame(&[(0,100,300),(2,200,800)]),768,2304,[48,48],invert),[0,0]);
            for n in 1..48 {assert_eq!(s.update(&frame(&[(0,100+n,300+n),(2,200+n,800+n)]),768,2304,[48,48],invert),[0,0]);}
            assert_eq!(s.update(&frame(&[(0,148,348),(2,248,848)]),768,2304,[48,48],invert),[if invert[0]{-1}else{1},if invert[1]{1}else{-1}]);
        }
        let mut s=Scroll::default();s.update(&frame(&[(0,100,300),(1,200,800)]),768,2304,[0,48],[false,true]);
        // Only one contact moves: half its travel is the centroid displacement.
        assert_eq!(s.update(&frame(&[(0,196,396),(1,200,800)]),768,2304,[0,48],[false,true]),[0,1]);
    }
    #[test] fn lift_replacement_and_bad_frames_rebase_without_jump() {
        let start=frame(&[(0,100,300),(1,200,800)]);
        let moved=frame(&[(0,300,500),(1,400,1000)]);
        for reason in 0..7 {
            let mut s=Scroll::default();s.update(&start,768,2304,[144;2],[false,true]);
            let mut bad=start;
            match reason {0=>bad=frame(&[]),1=>bad=frame(&[(0,100,300)]),2=>bad[14]|=0x80,3=>bad[12]|=0x10,4=>bad[15]=0,5=>bad[14]=3,_=>bad=frame(&[(0,100,300),(2,200,800)])};
            assert_eq!(s.update(&bad,768,2304,[144;2],[false,true]),[0;2]);
            assert_eq!(s.update(&moved,768,2304,[144;2],[false,true]),[0;2]);
        }
    }
    #[test] fn pinch_and_stationary_taps_do_not_scroll() {
        let mut s=Scroll::default();let start=frame(&[(0,100,300),(1,300,1100)]);
        s.update(&start,768,2304,[48;2],[false,true]);
        assert_eq!(s.update(&frame(&[(0,150,400),(1,250,1000)]),768,2304,[48;2],[false,true]),[0;2]);
        assert_eq!(s.update(&start,768,2304,[48;2],[false,true]),[0;2]);
    }
    #[test] fn merged_fingers_keep_scrolling_until_lift_without_centroid_jump() {
        let mut s=Scroll::default();
        let mut one=frame(&[(0,300,900)]);
        one[2..4].copy_from_slice(&48i16.to_le_bytes());
        assert_eq!(s.update(&one,768,2304,[48;2],[false,true]),[0;2]);
        assert!(!s.active()); // A fresh single finger is still a cursor.
        s.update(&frame(&[(0,100,300),(1,300,1100)]),768,2304,[48;2],[false,true]);
        assert!(s.active());
        // A merge relocates the centroid; ignore that first frame even if the
        // device has a stale relative delta, then accept subsequent movement.
        assert_eq!(s.update(&one,768,2304,[48;2],[false,true]),[0;2]);
        assert_eq!(s.update(&one,768,2304,[48;2],[false,true]),[0,1]);
        assert!(s.active());
        let split=frame(&[(0,100,500),(1,300,1300)]);
        assert_eq!(s.update(&split,768,2304,[48;2],[false,true]),[0;2]);
        assert_eq!(s.update(&frame(&[(0,100,548),(1,300,1348)]),768,2304,[48;2],[false,true]),[0,1]);
        assert_eq!(s.update(&frame(&[]),768,2304,[48;2],[false,true]),[0;2]);
        assert!(!s.active());
        assert_eq!(s.update(&one,768,2304,[48;2],[false,true]),[0;2]);
    }
    #[test] fn merge_split_preserves_fraction_but_noise_and_replacement_reset_it() {
        for stop in [false,true] {
            let mut s=Scroll::default();
            s.update(&frame(&[(0,100,300),(1,300,1100)]),768,2304,[48;2],[false,true]);
            assert_eq!(s.update(&frame(&[(0,100,324),(1,300,1124)]),768,2304,[48;2],[false,true]),[0;2]);
            let mut merged=frame(&[(0,200,724)]);
            merged[2..4].copy_from_slice(&24i16.to_le_bytes());
            assert_eq!(s.update(&merged,768,2304,[48;2],[false,true]),[0;2]);
            if stop {let mut bad=merged;bad[14]|=0x80;s.update(&bad,768,2304,[48;2],[false,true]);}
            assert_eq!(s.update(&merged,768,2304,[48;2],[false,true]),if stop {[0;2]} else {[0,1]});
        }
        let mut s=Scroll::default();
        s.update(&frame(&[(0,100,300),(1,300,1100)]),768,2304,[48;2],[false,true]);
        s.update(&frame(&[(0,100,324),(1,300,1124)]),768,2304,[48;2],[false,true]);
        s.update(&frame(&[(2,200,724)]),768,2304,[48;2],[false,true]);
        let mut replacement=frame(&[(2,200,748)]);
        replacement[2..4].copy_from_slice(&24i16.to_le_bytes());
        assert_eq!(s.update(&replacement,768,2304,[48;2],[false,true]),[0;2]);
    }
}
