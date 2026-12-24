// Reports an agent wrote, and the pictures one run left. A report's text is a list of blocks: [kind, ...values].
const reports = [
  {
    a: 3,
    title: '12월 제작비 점검 메모',
    summary: '영수증 세 묶음의 상태',
    goal: null,
    versions: [
      {
        at: '3일 전',
        body: [
          ['h', '점검한 것'],
          ['p', '영수증 세 묶음을 금액과 맞췄습니다. 합계는 500,000원입니다.'],
          ['h', '결과'],
          ['table', '항목,수량,금액(원),원본', '교통,2,68000,없음\n인쇄,120,252000,없음\n녹음,3,180000,확인'],
          ['quote', '교통비와 인쇄비는 원본 영수증이 없습니다.'],
          ['code', '계산식', '68000 + 252000 + 180000 = 500000'],
          ['ol', '교통비 원본 받기\n인쇄비 원본 받기'],
        ],
      },
    ],
  },
  {
    a: 0,
    title: '겨울호 발행 준비 · 중간 보고',
    summary: '교정, 표지, 취재 동선까지',
    goal: 0,
    versions: [
      { at: '어제', body: [['p', '겨울호 발행에 남은 일을 모으기 시작했습니다.']] },
      { at: '2시간 전', body: [['p', '겨울호 발행에 남은 일을 목표별로 나눴습니다.'], ['h', '요약'], ['p', '목표 3개가 각각 한 단계씩 남았습니다.']] },
      {
        at: '12분 전',
        body: [
          ['lead', '겨울호 발행에 남은 일을 목표별로 모은 중간 보고입니다.'],
          ['decision', '겨울호 발행 승인', '12월 18일 오전 7시 예약 발행을 승인할지 답이 필요합니다.'],
          ['h', '요약'],
          ['p', '목표 3개가 모두 2단계를 마쳤고 한 단계씩 남았습니다.'],
          ['h', '목표별 진행'],
          [
            'table',
            '목표,담당,단계,마침,남음,파일,남은 단계',
            '겨울호 원고 교정,리나,3,2,1,겨울 바다 특집.md,마지막 문단 확인\n모바일 표지 제작,이든,3,2,1,모바일 표지 시안,최종 표지 내보내기\n취재 동선 정리,모아,3,2,1,해송 숲 취재 노트.md,현장 촬영 일정 확정',
          ],
          ['h', '다음 할 일'],
          ['ol', '마지막 배편 시간 대조\n표지 제목 위치 결정\n발행 승인'],
        ],
      },
    ],
  },
].map((r, id) => ({ id, ...r }))
// The last file was moved after the run ended, so its picture is gone while its name stays in the run's list.
const pictureRuns = [
  {
    a: 2,
    run: '내지 조판',
    files: [
      { name: '눈이 내린 능선.png', src: 'snow0.png', size: 47 },
      { name: '발자국이 지워지기 전에.png', src: 'snow1.png', size: 50 },
      { name: '능선 사진.png', src: null },
    ],
  },
].map((r, id) => ({ id, ...r }))
