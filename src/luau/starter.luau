--!strict
-- tapedeck api 1
--
-- This is Tapedeck's standard score, written out. Change what you like, press
-- Preview to see what it does to your whole history, then Apply.
local M = {}

-- Runs once, before anything is scored. Look things up here and hand them on:
-- whatever you return arrives as `prep` below.
function M.prepare(ctx)
	return {}
end

-- Runs for every listen. Return a number from 0 to 100, nil to leave it
-- unscored, or { score = 90, badge = "Tubes", reason = "+5 for the amp" }.
function M.score_listen(listen, prep, ctx)
	-- Records, tapes and concerts have no digital delivery to grade.
	if listen.medium == "vinyl" or listen.medium == "cassette" or listen.medium == "live" then
		return listen.standard_score
	end

	-- How faithfully it reached you: 1 is transparent, and a lossy codec, a
	-- Bluetooth link or a transcode is less. nil when nobody said.
	local delivery = listen.standard.delivery
	if delivery == nil then
		return nil
	end

	local score = 100 * delivery
	-- Hi-res breaks ties between transparent listens, and no more.
	if delivery >= 1 and listen.standard.hires then
		score += 2
	end
	return math.min(score, 100)
end

-- You can also add score_session(session, prep, ctx), score_album(album, prep,
-- ctx) and score_artist(artist, prep, ctx). Without them, those keep the
-- average of their listens.

return M
