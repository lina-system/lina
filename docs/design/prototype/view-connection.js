const connectionState = new URLSearchParams(location.search).get('disconnected')
const connectionBanner = () => {
  if (connectionState === null) return ''
  const offline = connectionState === 'offline'
  return `<div class="connection-banner${offline ? ' is-offline' : ''}">${icon(offline ? 'offline' : 'reconnecting')}<span><b>${offline ? '연결 끊김' : '실시간 연결을 다시 잇는 중'}</b><small>마지막 갱신 22:46</small></span></div>`
}
