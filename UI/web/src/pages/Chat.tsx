import React, { useEffect, useRef, useState } from 'react'
import { useLocation, useNavigate, useParams } from 'react-router-dom'
import { api, ApiError, can, Chat as ChatInfo, ChatMessage } from '../api'
import { useAuth } from '../auth'
import { useNarrow } from '../components/Grid'
import { useLoadView } from '../components/Skeleton'
import { Loading, Spinner, useConfirm, useToast } from '../components/ui'

/**
 * Chat: a question answered by the model, and the conversation that follows.
 * `/app/chat` is a new chat, `/app/chat/:id` an earlier one; the home page
 * sends a prompt that reads as a question here (`questions.ts`).
 *
 * An answer is one request that takes a few seconds: the question is drawn
 * at once with a skeleton where the answer will be. Answers arrive as HTML
 * rendered on the server from the model's Markdown (raw HTML escaped there).
 */
export default function Chat() {
  const { id } = useParams()
  const chatId = id ? Number(id) : null
  const nav = useNavigate()
  const loc = useLocation()
  const { me } = useAuth()
  const toast = useToast()
  const confirm = useConfirm()
  const narrow = useNarrow()
  const [chats, setChats] = useState<ChatInfo[] | null>(null)
  const [ready, setReady] = useState(true)
  const [messages, setMessages] = useState<ChatMessage[] | null>(chatId ? null : [])
  // The question being answered: shown as sent, with a skeleton under it.
  const [pending, setPending] = useState('')
  const [text, setText] = useState('')
  const [listOpen, setListOpen] = useState(false)
  const endRef = useRef<HTMLDivElement | null>(null)
  const boxRef = useRef<HTMLTextAreaElement | null>(null)
  // The chat an answer in flight belongs to, so one that lands after the
  // person has moved to another chat is not drawn into that one.
  const shown = useRef<number | null>(chatId)
  shown.current = chatId
  const sent = useRef(false)
  // A chat made by the answer just drawn: not to be fetched again.
  const fresh = useRef<number | null>(null)

  const loadChats = () =>
    api
      .get<{ items: ChatInfo[]; ready: boolean }>('/api/chat')
      .then((r) => {
        setChats(r.items)
        setReady(r.ready)
      })
      .catch(() => setChats([]))
  useEffect(() => {
    loadChats()
  }, [])

  useEffect(() => {
    setListOpen(false)
    if (!chatId) {
      setMessages([])
      return
    }
    // Just created here: its turns are already on screen.
    if (fresh.current === chatId) {
      fresh.current = null
      return
    }
    setMessages(null)
    api
      .get<{ messages: ChatMessage[] }>(`/api/chat/${chatId}`)
      .then((r) => setMessages(r.messages))
      .catch(() => nav('/app/chat', { replace: true }))
  }, [chatId])

  useEffect(() => {
    endRef.current?.scrollIntoView({ block: 'end' })
  }, [messages?.length, pending])

  const ask = async (question: string) => {
    const q = question.trim()
    if (!q || pending) return
    const at = chatId
    setPending(q)
    setText('')
    try {
      if (at) {
        const r = await api.post<{ messages: ChatMessage[] }>(`/api/chat/${at}`, { question: q })
        if (shown.current === at) setMessages((m) => [...(m || []), ...r.messages])
      } else {
        const r = await api.post<{ chat: ChatInfo; messages: ChatMessage[] }>('/api/chat', { question: q })
        if (shown.current === null) {
          fresh.current = r.chat.chat_id
          setMessages(r.messages)
          nav(`/app/chat/${r.chat.chat_id}`, { replace: true })
        }
      }
      loadChats()
    } catch (e) {
      // Nothing was stored or charged: the question goes back in the box.
      setText((t) => t || q)
      toast(e instanceof ApiError ? e.message : 'That could not be answered just now', true)
    } finally {
      setPending('')
      boxRef.current?.focus()
    }
  }

  // A question handed over by the home page is asked once, on arrival.
  useEffect(() => {
    const handed = (loc.state as { question?: string } | null)?.question
    if (!handed || sent.current) return
    sent.current = true
    nav(loc.pathname, { replace: true, state: null })
    ask(handed)
  }, [])

  const remove = async (c: ChatInfo) => {
    if (!(await confirm({ title: 'Delete this chat?', body: c.title, confirm: 'Delete', danger: true }))) return
    await api.del(`/api/chat/${c.chat_id}`)
    if (c.chat_id === chatId) nav('/app/chat', { replace: true })
    loadChats()
  }

  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      ask(text)
    }
  }

  const view = useLoadView(messages !== null)
  const mayAsk = can(me, 'plans') && ready
  const first = messages?.find((m) => m.role === 'user')?.body || pending
  const list = (
    <aside className="chat-list">
      <button className="btn chat-new" onClick={() => nav('/app/chat')}>
        New chat
      </button>
      {(chats || []).map((c) => (
        <div key={c.chat_id} className={'chat-item' + (c.chat_id === chatId ? ' on' : '')}>
          <button className="chat-open" onClick={() => nav(`/app/chat/${c.chat_id}`)} title={c.title}>
            {c.title || 'Untitled'}
          </button>
          <button className="chat-del" onClick={() => remove(c)} aria-label="Delete chat" title="Delete">
            ×
          </button>
        </div>
      ))}
    </aside>
  )

  return (
    <div className={'chat-page' + (narrow ? ' narrow' : '')}>
      {(!narrow || listOpen) && list}
      {(!narrow || !listOpen) && (
        <section className="chat-main">
          {(narrow || first) && (
            <div className="chat-bar">
              {narrow && (
                <button className="btn" onClick={() => setListOpen(true)}>
                  Chats
                </button>
              )}
              {first && can(me, 'plans') && (
                <button className="btn" onClick={() => nav('/app/plans/new', { state: { icp: first } })}>
                  Make it a search
                </button>
              )}
            </div>
          )}
          <div className="chat-turns">
            {messages === null || view !== 'ready' ? (
              view === 'skeleton' ? (
                <Loading />
              ) : null
            ) : (
              <>
                {messages.length === 0 && !pending && <h2 className="chat-hello">{ready ? 'Ask anything' : 'Chat is not set up yet'}</h2>}
                {messages.map((m) =>
                  m.role === 'user' ? (
                    <div key={m.chat_message_id} className="chat-q">
                      {m.body}
                    </div>
                  ) : (
                    <div key={m.chat_message_id} className="chat-a doc" dangerouslySetInnerHTML={{ __html: m.html || '' }} />
                  ),
                )}
                {pending && (
                  <>
                    <div className="chat-q">{pending}</div>
                    <div className="chat-a chat-wait" aria-label="Answering">
                      <span className="skel" />
                      <span className="skel" />
                      <span className="skel" />
                    </div>
                  </>
                )}
              </>
            )}
            <div ref={endRef} />
          </div>
          <form
            className="ask chat-ask"
            onSubmit={(e) => {
              e.preventDefault()
              ask(text)
            }}
          >
            <textarea
              ref={boxRef}
              className="ask-input"
              value={text}
              onChange={(e) => setText(e.target.value)}
              onKeyDown={onKey}
              rows={2}
              maxLength={8000}
              placeholder="Ask a question"
              disabled={!mayAsk}
              autoFocus
            />
            <div className="ask-actions">
              <span />
              <button className="btn primary" type="submit" disabled={!mayAsk || !text.trim() || !!pending}>
                {pending ? <Spinner /> : 'Ask →'}
              </button>
            </div>
          </form>
        </section>
      )}
    </div>
  )
}
