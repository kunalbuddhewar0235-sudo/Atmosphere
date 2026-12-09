#include "present_cadence_schedule.h"
#include <cassert>
#include <cstdint>
#include <iostream>
using peanuts::presentation::PresentCadenceSchedule;
static uint64_t run(uint32_t n,uint32_t d,uint32_t frames){
 PresentCadenceSchedule s;assert(s.configure(n,d));s.reset(1234567);uint64_t t=s.deadlineNs();
 for(uint32_t i=0;i<frames;++i){
  t=s.advance();
 }
 return t-1234567;
}
int main(){
 assert(run(30,1,30)==1000000000ULL);assert(run(50,1,50)==1000000000ULL);
 assert(run(60,1,60)==1000000000ULL);assert(run(120,1,120)==1000000000ULL);
 assert(run(30000,1001,30000)==1001000000000ULL);
 PresentCadenceSchedule s;assert(s.configure(50,1));s.reset(0);uint64_t prev=0;
 for(int i=0;i<50;++i){uint64_t d=s.advance();assert(d-prev==20000000ULL);prev=d;}
 assert(!s.configure(0,1));assert(!s.configured());assert(!s.configure(60,0));
 assert(!s.configure(60,1000001));assert(!s.configure(1000000001u,1));
 std::cout<<"Present cadence schedule tests: PASS\n";
}
