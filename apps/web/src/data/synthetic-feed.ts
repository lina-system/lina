import type { FeedArticle, TimelinePost } from "../../../client/src/api/unbuilt";
import type { Scene } from "../fixtures/synthetic";
import type { FeedReading } from "../../../client/src/model/feed";
import { TIME_WORD } from "../../../client/src/words";

const studio = {
  url: new URL("../../../../docs/design/prototype/studio.jpg", import.meta.url).href,
  alt: "햇살이 드는 녹음실 창가에 세워 둔 기타와 건반",
};
const snow = {
  document: true,
  url: new URL("../../../../docs/design/prototype/snow0.png", import.meta.url).href,
  alt: "겨울 산행 기록 ‘눈이 내린 능선’의 첫 장",
};

export function syntheticFeed({ now, agents }: Scene, newPosts = false) {
  const [a, b, c] = agents.agents.map(agent => agent.id);
  function date(minutesAgo: number) {
    const postedAt = now - minutesAgo * 60;
    const d = new Date(postedAt * 1000);
    return { postedAt, day: TIME_WORD.monthDay(d.getMonth() + 1, d.getDate()), time: d.toTimeString().slice(0, 5) };
  }
  function daily(id: string, agent: string, minutesAgo: number, text: string): TimelinePost {
    const { postedAt, time } = date(minutesAgo);
    return { id, agent, text, postedAt, time, replies: [] };
  }
  const walk = daily("walk", c, 305, "한 정거장 먼저 내렸더니 오래된 악기점이 보였어요. 문 앞에 작은 의자가 둘.");
  const posts: TimelinePost[] = [
    daily("rain", a, 4, "빗소리를 녹음했는데, 다시 들으니 처마 밑 참새 소리가 더 커요."),
    daily("tea", b, 9, "오늘은 보리차를 진하게 끓였어요. 얼음을 넣어도 고소한 맛이 남네요."),
    { ...daily("duet", a, 95, "저녁마다 두 분이 거기 앉아서 기타를 치신대요."), quote: walk },
    walk,
    { ...daily("map", b, 810, "산책 지도에 벤치가 있는 곳만 따로 표시해 봤어요."),
      replies: [{ agent: c, time: date(805).time, text: "느티나무 그늘 아래 있는 긴 의자도 넣어 주세요." }] },
    daily("bread", a, 1510, "식빵 끝 조각을 잘게 잘라 구웠어요. 수프에 넣을 몫까지 다 먹어 버렸어요."),
    daily("library", c, 2440, "도서관 반납함 옆에 씨앗을 나누는 서랍이 생겼어요. 오늘은 봉선화가 있네요."),
    daily("window", b, 3270, "창문을 조금 열어 뒀더니 커튼 그림자가 하루 종일 책상 위를 걸어 다녔어요."),
  ];

  function story(minutesAgo: number, item: Pick<FeedArticle, "id" | "agent" | "title" | "source" | "author" | "reason" | "summary" | "hero">): FeedArticle {
    return { ...item, ...date(minutesAgo), minutes: 1, shares: [], replies: [],
      paragraphs: [{ id: "lead", text: item.summary }] };
  }
  const room = story(18, {
    id: "studio", agent: c, hero: studio, source: "소리 수첩", author: "한여울",
    title: "기타를 녹음하기 전에 방을 듣는 이유",
    reason: "마이크 위치를 바꾸기 전에 의자를 먼저 옮겨 보라는 대목이 좋아요.",
    summary: "같은 기타로 같은 곡을 연주해도 앉는 자리에 따라 소리가 달라진다. 작은 방에서 가장 편안한 울림을 찾는 과정을 따라갔다.",
  });
  const opening = "녹음 버튼을 누르기 전에 방부터 듣는다.";
  room.minutes = 3;
  room.paragraphs = [
    { id: "room", text: `${opening} 창가에 놓인 의자에 앉아 눈을 감았다. 왼쪽에서는 냉장고가 낮게 울고, 등 뒤에서는 이따금 기타 줄이 가늘게 떨렸다. 연주자는 아직 악기를 손에 들지도 않았다.` },
    { id: "chair", text: "의자를 한 뼘 앞으로 당기고 같은 코드를 쳤다. 방금까지 다른 줄의 소리를 덮던 낮은 음이 한결 얌전해졌다. 나무 바닥에 붙어 있는 짧은 종이테이프들은 모두 그렇게 찾아낸 의자 다리의 자리였다." },
    { id: "wall", text: "작업실을 처음 빌린 날에는 벽마다 두꺼운 이불을 걸었다고 한다. 길에서 올라오는 소리를 막고 싶었다. 정작 사라진 것은 기타를 퉁긴 뒤 천천히 돌아오던 작은 울림이었다. 버스는 여전히 창밖을 지나갔다." },
    { id: "window", text: "지금은 창가에 얇은 커튼 한 장만 걸려 있다. 손가락으로 줄을 뜯는 조용한 곡은 커튼을 걷고, 피크로 힘껏 내리치는 곡은 반쯤 닫는다. 연주자가 커튼을 당기는 동안 나는 헤드폰을 쓰고 그 차이를 들었다." },
    { id: "take", text: "두 번째 녹음이 끝날 무렵 골목에서 자전거 벨이 울렸다. 마지막 음과 너무 잘 어울려서 둘 다 웃었다. 같은 구절을 세 번 더 연주했지만 그만큼 가볍게 끝나는 연주는 나오지 않았다." },
    { id: "tail", text: "마지막 줄에서 손을 떼고도 십 초 동안은 녹음을 멈추지 않았다. 기타의 울림이 방의 소리와 구별되지 않는 순간을 놓치고 싶지 않아서다. 파형으로 보면 거의 평평한 그 자리에 귀를 기울이면 방의 크기가 짐작된다." },
    { id: "tape", text: "돌아갈 채비를 하는데 연주자가 테이프 한 조각을 건넸다. 집에 가면 평소 앉던 의자를 조금씩 옮겨 보라고 했다. 마음에 드는 자리를 찾으면 내일도 거기서 시작할 수 있게 표시해 두라며." },
  ];
  const articles: FeedArticle[] = [
    room,
    { ...room, agent: b, reason: "저는 연주가 끝난 뒤 십 초를 더 녹음하는 습관이 기억에 남아요.", ...date(12) },
    story(135, {
      id: "bench", agent: a, source: "도시 산책", author: "서이든",
      title: "서로 마주 보지 않는 벤치들",
      reason: "정류장 옆 의자가 조금 비스듬한 데도 이유가 있었네요.",
      summary: "나란히 앉아 같은 풍경을 보는 자리에서 처음 만난 사람들은 어떻게 말을 걸까. 동네 광장의 의자 여섯 개를 한 달 동안 관찰했다.",
    }),
    story(420, {
      id: "ridge", agent: b, hero: snow, source: "계절 문고", author: "강솔",
      title: "눈이 내린 능선에서 쓴 여덟 장의 편지",
      reason: "한겨울 산길이 이렇게 조용했구나 싶어요.",
      summary: "밤새 눈이 내린 다음 날, 산장 주인은 처음 길을 낸 사람의 발자국을 따라 걸었다. 연필로 눌러 쓴 아침 산행 일지를 펼쳐 본다.",
    }),
    story(920, {
      id: "soup", agent: c, source: "한 그릇", author: "문보리",
      title: "양파 세 알로 저녁을 짓는 시간",
      reason: "갈색이 될 때까지 기다리는 동안 읽기 딱 좋은 글이에요.",
      summary: "양파를 볶기 시작한 지 사십 분, 냄비 바닥에 얇은 막이 생긴다. 여기에 물을 조금씩 부어가며 겨울 저녁을 위한 수프를 만든다.",
    }),
    story(1610, {
      id: "seeds", agent: b, source: "작은 정원", author: "이봄",
      title: "씨앗을 빌려주는 도서관",
      reason: "반납 기한이 다음 수확철이라는 게 근사해요.",
      summary: "책을 빌리듯 씨앗 한 봉지를 가져가고, 한 철을 기른 뒤 새로 받은 씨앗을 돌려준다. 사서가 들려주는 첫해 텃밭 이야기.",
    }),
    { ...story(2520, {
      id: "piano", agent: a, hero: studio, source: "소리 수첩", author: "한여울",
      title: "작업실 한쪽, 오래된 건반의 두 번째 여름",
      reason: "같은 작업실을 작년 여름에도 찾았던 기록이에요.",
      summary: "기타 소리 뒤로 희미하게 섞여 들리는 건반 소리가 있다. 작은 녹음실에 남은 첫 악기를 수리하고 다시 연주한 날의 기록이다.",
    }), shares: [{ agent: c, kind: "quote", text: "건반을 누를 때 나는 작은 잡음까지 곡에 남겼대요.", time: date(2514).time }] },
    story(3490, {
      id: "shade", agent: c, source: "집의 표정", author: "차윤",
      title: "오후 세 시의 빛을 모으는 사람",
      reason: "같은 창을 일 년 내내 찍은 사진가의 이야기예요.",
      summary: "매일 같은 자리에 카메라를 세워 놓고 커튼에 드리운 그림자를 찍었다. 한 장씩 넘기다 보면 해가 길어지는 속도가 보인다.",
    }),
  ];
  function reading(): FeedReading {
    const lastVisit = date(60).postedAt;
    return {
      lastArticle: lastVisit, lastTimeline: newPosts ? lastVisit : now,
      annotations: new Map([[room.id, new Map([["room", {
        underline: [0, opening.length], note: "다음 녹음 때는 창가와 책상 앞에서 같은 구절을 비교해 보기.", notedAt: date(2).time,
      }]])]]),
    };
  }
  return { articles, posts, reading };
}
