#pragma once
#include <cstdint>
namespace peanuts::presentation {
enum class PresentTimingMode { Fifo, Mailbox };
struct PresentationTimingAuditInput {
 bool functionsAvailable=true;
 uint64_t successfulPresentRequests=0,uniqueTimingRecords=0,nonzeroActualTimestampRecords=0,zeroActualTimestampRecords=0;
 uint64_t duplicateRecords=0,queryFailures=0,readFailures=0,incompleteReadRetryExhaustions=0,mailboxNotDisplayedRecords=0;
 bool finalDrainTimedOut=false,finalDrainStable=false,retirementDrainTimedOut=false;
};
struct PresentationTimingAuditResult {
 uint64_t unreturnedRequests=0;
 double recordCoveragePercent=0.0,timestampCoveragePercent=0.0,returnedRecordTimestampCoveragePercent=0.0;
 bool collectionPassed=false,recordCoverageComplete=false,validationPassed=false;
 const char* coveragePolicy="UNAVAILABLE";
 const char* integrityStatus="UNAVAILABLE_NO_RECORDS";
};
inline PresentationTimingAuditResult evaluatePresentationTimingAudit(PresentTimingMode mode,const PresentationTimingAuditInput& input){
 PresentationTimingAuditResult result{};
 const uint64_t requests=input.successfulPresentRequests,records=input.uniqueTimingRecords,timestamps=input.nonzeroActualTimestampRecords;
 result.unreturnedRequests=requests>records?requests-records:0;
 result.recordCoveragePercent=requests?100.0*static_cast<double>(records)/static_cast<double>(requests):0.0;
 result.timestampCoveragePercent=requests?100.0*static_cast<double>(timestamps)/static_cast<double>(requests):0.0;
 result.returnedRecordTimestampCoveragePercent=records?100.0*static_cast<double>(timestamps)/static_cast<double>(records):0.0;
 result.recordCoverageComplete=requests>0&&records==requests;
 result.coveragePolicy=mode==PresentTimingMode::Mailbox?"MAILBOX_UNDISPLAYED_IMAGES_MAY_HAVE_NO_TIMING_RECORD":"FIFO_EXPECTS_A_TIMING_RECORD_PER_SUCCESSFUL_PRESENT";
 if(!input.functionsAvailable){result.integrityStatus="UNAVAILABLE_FUNCTIONS";return result;}
 if(input.queryFailures>0){result.integrityStatus="QUERY_ERROR";return result;}
 if(input.readFailures>0){result.integrityStatus="READ_ERROR";return result;}
 if(input.incompleteReadRetryExhaustions>0||input.finalDrainTimedOut||input.retirementDrainTimedOut||!input.finalDrainStable){result.integrityStatus="INCOMPLETE_DRAIN";return result;}
 if(requests==0||records==0){result.integrityStatus="UNAVAILABLE_NO_RECORDS";return result;}
 if(records>requests||timestamps>records||input.mailboxNotDisplayedRecords>records){
  result.integrityStatus="INVALID_RECORD_COUNTS";return result;
 }
 if(input.duplicateRecords>0){result.integrityStatus="DUPLICATE_RECORDS";return result;}
 result.collectionPassed=true;
 if(mode==PresentTimingMode::Mailbox){
  if(input.zeroActualTimestampRecords!=input.mailboxNotDisplayedRecords){
   result.collectionPassed=false;
   result.integrityStatus="MAILBOX_UNCLASSIFIED_ZERO_TIMESTAMPS";
   return result;
  }
  const uint64_t displayedRecords=records-input.mailboxNotDisplayedRecords;
  if(displayedRecords==0||timestamps==0){
   result.integrityStatus="MAILBOX_NO_DISPLAYED_TIMESTAMPS";
   return result;
  }
  if(timestamps!=displayedRecords){
   result.collectionPassed=false;
   result.integrityStatus="MAILBOX_DISPLAYED_TIMESTAMP_COUNT_MISMATCH";
   return result;
  }
  if(result.unreturnedRequests>0||input.mailboxNotDisplayedRecords>0)
   result.integrityStatus="MAILBOX_SPARSE_RECORDS_ALLOWED";
  else result.integrityStatus="COMPLETE_RECORD_COVERAGE";
  result.validationPassed=true;return result;
 }
 if(result.unreturnedRequests>0||input.zeroActualTimestampRecords>0){result.integrityStatus="PARTIAL_RECORD_COVERAGE";return result;}
 result.integrityStatus="COMPLETE_RECORD_COVERAGE";
 result.validationPassed=result.recordCoverageComplete&&result.timestampCoveragePercent>=99.0;
 return result;
}
} // namespace peanuts::presentation
