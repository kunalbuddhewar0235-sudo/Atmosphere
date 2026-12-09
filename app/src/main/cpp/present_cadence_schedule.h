#pragma once
#include <cstdint>
namespace peanuts::presentation {
class PresentCadenceSchedule {
public:
 bool configure(uint32_t fpsNumerator,uint32_t fpsDenominator){
  if(fpsNumerator==0||fpsDenominator==0||fpsDenominator>1000000u||fpsNumerator>1000000000u){configured_=false;return false;}
  const uint64_t periodNumeratorNs=1000000000ULL*static_cast<uint64_t>(fpsDenominator);
  if(periodNumeratorNs<fpsNumerator){configured_=false;return false;}
  fpsNumerator_=fpsNumerator;baseIntervalNs_=periodNumeratorNs/fpsNumerator_;remainderNs_=periodNumeratorNs%fpsNumerator_;remainderAccumulator_=0;configured_=baseIntervalNs_>0;return configured_;
 }
 void reset(uint64_t nowNs){deadlineNs_=nowNs;remainderAccumulator_=0;}
 uint64_t advance(){
  if(!configured_)return 0;
  deadlineNs_+=baseIntervalNs_;remainderAccumulator_+=remainderNs_;
  if(remainderAccumulator_>=fpsNumerator_){deadlineNs_+=remainderAccumulator_/fpsNumerator_;remainderAccumulator_%=fpsNumerator_;}
  return deadlineNs_;
 }
 bool configured()const{return configured_;}
 uint64_t baseIntervalNs()const{return baseIntervalNs_;}
 uint64_t deadlineNs()const{return deadlineNs_;}
private:
 uint64_t deadlineNs_=0,baseIntervalNs_=0,remainderNs_=0,remainderAccumulator_=0;
 uint32_t fpsNumerator_=0;bool configured_=false;
};
} // namespace peanuts::presentation
